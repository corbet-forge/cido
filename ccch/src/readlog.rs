//! Read reports: which store keys this edge served, how often, and pack metadata.
//!
//! The store never sees a hit on an edge's disk, so each edge reports its uses. One file per UTC
//! day (gzip) is kept in the spool and shipped to `_ccch/reads/<edge>/<YYYY-MM-DD>.tsv.gz` in the
//! store; the sweeper merges them into its summary.
//!
//! Format v2 starts with `# ccch-readlog v2`, followed by
//! `<key>\t<last_use>\t<reads>\t<compile_ms>\t<target>`.
//! Old v1 files have no header and `<key>\t<last_use>` lines; decoding treats each v1 line as 1 read.

use crate::backend::Backend;
use anyhow::{Context, Result};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use time::OffsetDateTime;
use time::macros::format_description;

pub const STORE_PREFIX: &str = "_ccch/reads/";
/// What an edge was asked for and did not have, in the same format as the reads (`figure.rs`).
pub const MISSES_PREFIX: &str = "_ccch/misses/";
const V2_HEADER: &str = "# ccch-readlog v2";
/// Local report files older than this many days are deleted once shipped.
const KEEP_LOCAL_DAYS: i64 = 3;
/// Maximum compressed bytes inspected from the start of a kache v3 pack.
pub const MAX_PACK_HEAD: usize = 256 * 1024;
/// Maximum `meta.json` size accepted from the first tar member (real ones are ~1 to 3 KB).
const MAX_META_JSON_BYTES: usize = 256 * 1024;
/// Upper bound on zstd blocks inspected within the 256 KB head to complete `meta.json`.
const MAX_PACK_HEAD_BLOCKS: usize = 32;
const ZSTD_MAGIC: u32 = 0xFD2F_B528;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackMeta {
    /// Compile time in milliseconds from `meta.json`, or 0 if unknown.
    pub compile_ms: u64,
    /// Target triple from `meta.json`, empty if unknown.
    pub target: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// Unix seconds of the day's last read, or 0 if only pack metadata was seen on a write.
    pub last_use: i64,
    /// Number of reads served on this day.
    pub reads: u64,
    /// Compile time in milliseconds from a pack's `meta.json`, or 0 if unknown.
    pub compile_ms: u64,
    /// Target triple from a pack's `meta.json`, empty if unknown.
    pub target: String,
}

pub fn date_of(ts: i64) -> String {
    let t = OffsetDateTime::from_unix_timestamp(ts).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    t.format(&format_description!("[year]-[month]-[day]"))
        .unwrap_or_default()
}

/// True if `key` is a kache v3 pack (`.../v3/packs/<crate>/<key>.tar.zst`).
pub fn is_pack_key(key: &str) -> bool {
    key.contains("/v3/packs/") && key.ends_with(".tar.zst")
}

fn clean_target(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.is_empty() || s.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        return None;
    }
    Some(s)
}

/// Extracts `compile_time_ms` (> 0) and `target` from a `meta.json` body, if either is present.
pub fn parse_pack_meta(json: &[u8]) -> Option<PackMeta> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let compile_ms = v
        .get("compile_time_ms")
        .and_then(|n| {
            if let Some(u) = n.as_u64() {
                (u > 0).then_some(u)
            } else if let Some(f) = n.as_f64() {
                (f.is_finite() && f > 0.0 && f <= u64::MAX as f64)
                    .then(|| (f.round() as u64).max(1))
            } else {
                None
            }
        })
        .unwrap_or(0);
    let target = v
        .get("target")
        .and_then(|t| t.as_str())
        .and_then(clean_target)
        .unwrap_or("")
        .to_string();
    if compile_ms == 0 && target.is_empty() {
        return None;
    }
    Some(PackMeta { compile_ms, target })
}

enum TarHead {
    NeedMore,
    Reject,
    Complete(usize),
}

fn cstr(field: &[u8]) -> &[u8] {
    match field.iter().position(|&b| b == 0) {
        Some(i) => &field[..i],
        None => field,
    }
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    let s = cstr(field);
    let trimmed = s.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in trimmed {
        if !(b'0'..=b'7').contains(&b) {
            return None;
        }
        val = val.checked_mul(8)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(val)
}

fn parse_tar_size(field: &[u8]) -> Option<u64> {
    if field.len() != 12 {
        return None;
    }
    if (field[0] & 0x80) != 0 {
        // GNU base-256 positive size: reject negative values or anything overflowing u64.
        if (field[0] & 0x7f) != 0 || field[1..4] != [0; 3] {
            return None;
        }
        return Some(u64::from_be_bytes(field[4..12].try_into().ok()?));
    }
    parse_tar_octal(field)
}

fn parse_tar_first_member(data: &[u8]) -> TarHead {
    if data.len() < 512 {
        return TarHead::NeedMore;
    }
    let hdr = &data[..512];
    let Some(want_sum) = parse_tar_octal(&hdr[148..156]) else {
        return TarHead::Reject;
    };
    let sum: u64 = hdr[..148]
        .iter()
        .chain(hdr[156..512].iter())
        .map(|&b| u64::from(b))
        .sum::<u64>()
        + 8 * u64::from(b' ');
    if sum != want_sum {
        return TarHead::Reject;
    }
    // Only regular files ('0' or NUL).
    if hdr[156] != b'0' && hdr[156] != 0 {
        return TarHead::Reject;
    }
    let Ok(name) = std::str::from_utf8(cstr(&hdr[..100])) else {
        return TarHead::Reject;
    };
    let prefix = if &hdr[257..262] == b"ustar" {
        let Ok(p) = std::str::from_utf8(cstr(&hdr[345..500])) else {
            return TarHead::Reject;
        };
        p
    } else {
        ""
    };
    let is_meta = (prefix.is_empty() && (name == "meta.json" || name == "./meta.json"))
        || (prefix == "." && name == "meta.json");
    if !is_meta {
        return TarHead::Reject;
    }
    let Some(size) = parse_tar_size(&hdr[124..136]) else {
        return TarHead::Reject;
    };
    if size == 0 || size > MAX_META_JSON_BYTES as u64 {
        return TarHead::Reject;
    }
    let size = size as usize;
    if data.len() < 512 + size {
        return TarHead::NeedMore;
    }
    TarHead::Complete(size)
}

/// Decompresses the head of a kache v3 `.tar.zst` pack (at most `MAX_PACK_HEAD` compressed bytes)
/// just far enough to finish the first tar member (`meta.json`) and returns `compile_time_ms` and
/// `target`. Returns `None` if the pack is not zstd, truncated before `meta.json` completes, starts
/// with a different tar member, or has neither field.
pub fn pack_meta_from_pack_head(head: &[u8]) -> Option<PackMeta> {
    let head = &head[..head.len().min(MAX_PACK_HEAD)];

    // Skip any leading zstd skippable frames (RFC 8878 section 3.1.2).
    let mut pos = 0usize;
    loop {
        if head.len().saturating_sub(pos) < 4 {
            return None;
        }
        let magic = u32::from_le_bytes(head[pos..pos + 4].try_into().ok()?);
        if (0x184D_2A50..=0x184D_2A5F).contains(&magic) {
            if head.len().saturating_sub(pos) < 8 {
                return None;
            }
            let skip = u32::from_le_bytes(head[pos + 4..pos + 8].try_into().ok()?) as usize;
            pos = pos.checked_add(8)?.checked_add(skip)?;
            if pos > head.len() {
                return None;
            }
        } else {
            break;
        }
    }

    let frame = &head[pos..];
    if frame.len() < 6 || u32::from_le_bytes(frame[..4].try_into().ok()?) != ZSTD_MAGIC {
        return None;
    }
    let fhd = frame[4];
    // Reserved bit (bit 3) must be zero per RFC 8878.
    if (fhd & 0x08) != 0 {
        return None;
    }
    let single_segment = (fhd & 0x20) != 0;
    let window_bytes = usize::from(!single_segment);
    let dict_bytes = match fhd & 0x03 {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 4,
        _ => unreachable!(),
    };
    let fcs_bytes = match fhd >> 6 {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        3 => 8,
        _ => unreachable!(),
    };
    let header_len = 5 + window_bytes + dict_bytes + fcs_bytes;
    if frame.len() < header_len {
        return None;
    }

    // Locate complete zstd blocks inside the head slice without reading past them.
    struct BlockSpan {
        header_offset: usize,
        end_offset: usize,
        last: bool,
    }
    let mut blocks = Vec::new();
    let mut off = header_len;
    while blocks.len() < MAX_PACK_HEAD_BLOCKS && frame.len().saturating_sub(off) >= 3 {
        let b0 = frame[off];
        let b1 = frame[off + 1];
        let b2 = frame[off + 2];
        let last = (b0 & 0x01) != 0;
        let btype = (b0 >> 1) & 0x03;
        let bsize = usize::from(b0 >> 3) | (usize::from(b1) << 5) | (usize::from(b2) << 13);
        if btype == 3 || bsize > 128 * 1024 {
            return None;
        }
        let body_len = if btype == 1 { 1 } else { bsize };
        let end = off.checked_add(3)?.checked_add(body_len)?;
        if end > frame.len() {
            // Cut off in the middle of this block.
            break;
        }
        blocks.push(BlockSpan {
            header_offset: off,
            end_offset: end,
            last,
        });
        off = end;
        if last {
            break;
        }
    }
    if blocks.is_empty() {
        return None;
    }

    // Decode starting from the first block only; a normal pack's first block is up to 128 KB
    // uncompressed, so `meta.json` completes on the first pass. If an encoder flushed tiny blocks,
    // grow the prefix until `meta.json` completes or we run out of complete blocks in the head.
    let mut count = 1usize;
    loop {
        let last_blk = &blocks[count - 1];
        let mut prefix = frame[..last_blk.end_offset].to_vec();
        // Clear Content_Checksum_flag so ruzstd does not expect trailing checksum bytes when we
        // stop before the end of a multi-block frame.
        prefix[4] &= !0x04;
        // Mark the chosen block as the last block so ruzstd drains its decode buffer right away
        // instead of holding back bytes up to the frame's declared window size.
        prefix[last_blk.header_offset] |= 0x01;

        let mut cursor: &[u8] = &prefix;
        let mut dec = ruzstd::decoding::FrameDecoder::new();
        dec.init(&mut cursor).ok()?;
        dec.decode_blocks(&mut cursor, ruzstd::decoding::BlockDecodingStrategy::All)
            .ok()?;
        let decoded = dec.collect()?;

        match parse_tar_first_member(&decoded) {
            TarHead::Complete(size) => {
                return parse_pack_meta(&decoded[512..512 + size]);
            }
            TarHead::Reject => return None,
            TarHead::NeedMore => {
                if last_blk.last || count >= blocks.len() {
                    return None;
                }
                count = (count * 2).min(blocks.len());
            }
        }
    }
}

/// Reads at most the first `MAX_PACK_HEAD` bytes of a pack body (`<= size`) from disk and
/// extracts `compile_time_ms` and `target` from its leading `meta.json` tar member.
pub fn pack_meta_from_pack_file(path: &Path, size: u64) -> Option<PackMeta> {
    if size == 0 {
        return None;
    }
    let limit = size.min(MAX_PACK_HEAD as u64);
    let f = std::fs::File::open(path).ok()?;
    let mut head = Vec::with_capacity(limit.min(64 * 1024) as usize);
    f.take(limit).read_to_end(&mut head).ok()?;
    pack_meta_from_pack_head(&head)
}

pub fn encode(map: &HashMap<String, Entry>) -> Result<Vec<u8>> {
    let mut keys: Vec<_> = map.iter().collect();
    keys.sort_by_key(|(a, _)| *a);
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    writeln!(gz, "{V2_HEADER}")?;
    for (k, e) in keys {
        let target = clean_target(&e.target).unwrap_or("");
        writeln!(
            gz,
            "{k}\t{}\t{}\t{}\t{target}",
            e.last_use, e.reads, e.compile_ms
        )?;
    }
    Ok(gz.finish()?)
}

fn parse_v2_line(line: &str) -> Option<(String, Entry)> {
    let (rest, target) = line.rsplit_once('\t')?;
    let (rest, ms_s) = rest.rsplit_once('\t')?;
    let (rest, reads_s) = rest.rsplit_once('\t')?;
    let (k, ts_s) = rest.rsplit_once('\t')?;
    Some((
        k.to_string(),
        Entry {
            last_use: ts_s.parse().ok()?,
            reads: reads_s.parse().ok()?,
            compile_ms: ms_s.parse().ok()?,
            target: clean_target(target).unwrap_or("").to_string(),
        },
    ))
}

fn parse_v1_line(line: &str) -> Option<(String, Entry)> {
    let (k, ts_s) = line.rsplit_once('\t')?;
    Some((
        k.to_string(),
        Entry {
            last_use: ts_s.parse().ok()?,
            reads: 1,
            compile_ms: 0,
            target: String::new(),
        },
    ))
}

pub fn decode(data: &[u8]) -> Result<Vec<(String, Entry)>> {
    let mut reader = BufReader::new(GzDecoder::new(data));
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(Vec::new());
    }
    let first = line.trim_end_matches(['\r', '\n']);
    let mut out = Vec::new();
    let is_v2 = first == V2_HEADER;
    if !is_v2 && let Some(e) = parse_v1_line(first) {
        out.push(e);
    }
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let s = line.trim_end_matches(['\r', '\n']);
        let parsed = if is_v2 {
            parse_v2_line(s)
        } else {
            parse_v1_line(s)
        };
        if let Some(e) = parsed {
            out.push(e);
        }
    }
    Ok(out)
}

#[derive(Default)]
struct DayState {
    day: String,
    entries: HashMap<String, Entry>,
    /// Pack keys already inspected (or started) today, so repeated disk hits of an unreadable pack
    /// do not re-decompress it on every read.
    inspected: HashSet<String>,
}

pub struct ReadLog {
    edge: String,
    prefix: &'static str,
    dir: PathBuf,
    current: Mutex<DayState>,
}

impl ReadLog {
    pub fn open(edge: &str, spool_dir: &Path) -> Result<ReadLog> {
        ReadLog::open_at(edge, spool_dir.join("reads"), STORE_PREFIX)
    }

    /// The same kind of log for what was asked for and is not there.
    pub fn open_misses(edge: &str, spool_dir: &Path) -> Result<ReadLog> {
        ReadLog::open_at(edge, spool_dir.join("misses"), MISSES_PREFIX)
    }

    fn open_at(edge: &str, dir: PathBuf, prefix: &'static str) -> Result<ReadLog> {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let today = date_of(crate::now_unix());
        let mut entries = HashMap::new();
        if let Ok(data) = std::fs::read(dir.join(format!("{today}.tsv.gz"))) {
            entries.extend(decode(&data).unwrap_or_default());
        }
        Ok(ReadLog {
            edge: edge.into(),
            prefix,
            dir,
            current: Mutex::new(DayState {
                day: today,
                entries,
                inspected: HashSet::new(),
            }),
        })
    }

    fn rotate_if_needed(&self, cur: &mut DayState, ts: i64) {
        let day = date_of(ts);
        if cur.day != day {
            let old = std::mem::take(cur);
            let _ = self.write_day(&old.day, &old.entries);
            cur.day = day;
        }
    }

    pub fn record(&self, key: &str, ts: i64) {
        let mut cur = self.current.lock().expect("read log lock");
        self.rotate_if_needed(&mut cur, ts);
        let e = cur.entries.entry(key.to_string()).or_default();
        e.reads += 1;
        if ts > e.last_use {
            e.last_use = ts;
        }
    }

    /// Claims a pack head inspection for `key`. When `force` is true (a write or a fetch from the
    /// store), always returns true. When `force` is false (a disk hit), returns true once per day
    /// while no pack metadata is known in today's report.
    pub fn begin_pack_inspect(&self, key: &str, ts: i64, force: bool) -> bool {
        let mut cur = self.current.lock().expect("read log lock");
        self.rotate_if_needed(&mut cur, ts);
        if force {
            cur.inspected.insert(key.to_string());
            return true;
        }
        if cur
            .entries
            .get(key)
            .is_some_and(|e| e.compile_ms > 0 || !e.target.is_empty())
        {
            return false;
        }
        cur.inspected.insert(key.to_string())
    }

    /// Records known pack metadata (`compile_ms` and `target`) without counting a read.
    pub fn record_pack_meta(&self, key: &str, ts: i64, meta: &PackMeta) {
        let target = clean_target(&meta.target).unwrap_or("");
        if meta.compile_ms == 0 && target.is_empty() {
            return;
        }
        let mut cur = self.current.lock().expect("read log lock");
        self.rotate_if_needed(&mut cur, ts);
        cur.inspected.insert(key.to_string());
        let e = cur.entries.entry(key.to_string()).or_default();
        if meta.compile_ms > 0 {
            e.compile_ms = meta.compile_ms;
        }
        if !target.is_empty() {
            e.target = target.to_string();
        }
    }

    /// True if today's report already holds pack metadata for `key`.
    pub fn has_pack_meta(&self, key: &str) -> bool {
        let cur = self.current.lock().expect("read log lock");
        cur.entries
            .get(key)
            .is_some_and(|e| e.compile_ms > 0 || !e.target.is_empty())
    }

    fn write_day(&self, day: &str, map: &HashMap<String, Entry>) -> Result<()> {
        if day.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(format!("{day}.tsv.gz"));
        let tmp = self.dir.join(format!(".{day}.tmp"));
        std::fs::write(&tmp, encode(map)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Writes the current day's report to the spool.
    pub fn flush(&self) -> Result<()> {
        let (day, map) = {
            let cur = self.current.lock().expect("read log lock");
            (cur.day.clone(), cur.entries.clone())
        };
        self.write_day(&day, &map)
    }

    /// Uploads every local report and drops old ones that are safely in the store.
    pub async fn ship(&self, backend: &Backend) -> Result<()> {
        self.flush()?;
        let today = date_of(crate::now_unix());
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|x| x == "gz")
                    && !p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            })
            .collect();
        files.sort();
        for p in files {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let day = name.trim_end_matches(".tsv.gz").to_string();
            let data = std::fs::read(&p)?;
            backend
                .put_bytes(
                    &format!("{}{}/{name}", self.prefix, self.edge),
                    data,
                    Some("application/gzip"),
                )
                .await
                .with_context(|| format!("shipping read report {name}"))?;
            if day < today && age_days(&day) > KEEP_LOCAL_DAYS {
                let _ = std::fs::remove_file(&p);
            }
        }
        Ok(())
    }
}

fn age_days(day: &str) -> i64 {
    let f = format_description!("[year]-[month]-[day]");
    match time::Date::parse(day, &f) {
        Ok(d) => (OffsetDateTime::now_utc().date() - d).whole_days(),
        Err(_) => i64::MAX,
    }
}

#[cfg(test)]
pub(crate) mod test_packs {
    /// Builds a standard USTAR tar archive from `(name, typeflag, body)` members.
    pub fn make_tar_typed(members: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(name, typeflag, body) in members {
            let mut hdr = [0u8; 512];
            hdr[..name.len()].copy_from_slice(name.as_bytes());
            hdr[100..108].copy_from_slice(b"0000644\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", body.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = typeflag;
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
            let chk = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(chk.as_bytes());
            out.extend_from_slice(&hdr);
            out.extend_from_slice(body);
            let pad = (512 - (body.len() % 512)) % 512;
            out.resize(out.len() + pad, 0);
        }
        // Standard two zero blocks ending a tar stream.
        out.resize(out.len() + 1024, 0);
        out
    }

    /// Builds a real `.tar.zst` pack from `(name, body)` regular file members.
    pub fn make_pack(members: &[(&str, &[u8])]) -> Vec<u8> {
        let typed: Vec<(&str, u8, &[u8])> = members.iter().map(|&(n, b)| (n, b'0', b)).collect();
        let tar = make_tar_typed(&typed);
        ruzstd::encoding::compress_to_vec(&tar[..], ruzstd::encoding::CompressionLevel::Fastest)
    }
}

#[cfg(test)]
mod tests {
    use super::test_packs::{make_pack, make_tar_typed};
    use super::*;

    #[test]
    fn encode_decode_round_trip() {
        let mut m = HashMap::new();
        m.insert(
            "kache/trusted/a".to_string(),
            Entry {
                last_use: 10,
                reads: 4,
                compile_ms: 1200,
                target: "x86_64-unknown-linux-gnu".into(),
            },
        );
        m.insert(
            "sccache/trusted/b\tc".to_string(),
            Entry {
                last_use: 20,
                reads: 1,
                compile_ms: 0,
                target: String::new(),
            },
        );
        let mut back = decode(&encode(&m).unwrap()).unwrap();
        back.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            back,
            vec![
                (
                    "kache/trusted/a".to_string(),
                    Entry {
                        last_use: 10,
                        reads: 4,
                        compile_ms: 1200,
                        target: "x86_64-unknown-linux-gnu".into(),
                    }
                ),
                (
                    "sccache/trusted/b\tc".to_string(),
                    Entry {
                        last_use: 20,
                        reads: 1,
                        compile_ms: 0,
                        target: String::new(),
                    }
                ),
            ]
        );
    }

    #[test]
    fn decodes_old_v1_format() {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        writeln!(gz, "kache/trusted/a\t100").unwrap();
        writeln!(gz, "sccache/trusted/b\tc\t200").unwrap();
        let data = gz.finish().unwrap();
        let back = decode(&data).unwrap();
        assert_eq!(
            back,
            vec![
                (
                    "kache/trusted/a".to_string(),
                    Entry {
                        last_use: 100,
                        reads: 1,
                        compile_ms: 0,
                        target: String::new(),
                    }
                ),
                (
                    "sccache/trusted/b\tc".to_string(),
                    Entry {
                        last_use: 200,
                        reads: 1,
                        compile_ms: 0,
                        target: String::new(),
                    }
                ),
            ]
        );
    }

    #[test]
    fn record_keeps_latest_and_persists() {
        let d = tempfile::tempdir().unwrap();
        let now = crate::now_unix();
        let log = ReadLog::open("e", d.path()).unwrap();
        log.record("k", now - 5);
        log.record("k", now);
        log.record("k", now - 10);
        log.record_pack_meta(
            "k",
            now,
            &PackMeta {
                compile_ms: 4500,
                target: "x86_64-unknown-linux-gnu".into(),
            },
        );
        log.record_pack_meta(
            "write-only",
            now,
            &PackMeta {
                compile_ms: 900,
                target: "wasm32-unknown-unknown".into(),
            },
        );
        log.flush().unwrap();
        let again = ReadLog::open("e", d.path()).unwrap();
        let cur = again.current.lock().unwrap();
        assert_eq!(
            cur.entries.get("k"),
            Some(&Entry {
                last_use: now,
                reads: 3,
                compile_ms: 4500,
                target: "x86_64-unknown-linux-gnu".into(),
            })
        );
        assert_eq!(
            cur.entries.get("write-only"),
            Some(&Entry {
                last_use: 0,
                reads: 0,
                compile_ms: 900,
                target: "wasm32-unknown-unknown".into(),
            })
        );
    }

    #[test]
    fn parse_pack_meta_handles_compile_time_and_target() {
        assert_eq!(
            parse_pack_meta(br#"{"compile_time_ms": 1234, "target": "x86_64-unknown-linux-gnu"}"#),
            Some(PackMeta {
                compile_ms: 1234,
                target: "x86_64-unknown-linux-gnu".into(),
            })
        );
        assert_eq!(
            parse_pack_meta(br#"{"compile_time_ms": 12.6}"#),
            Some(PackMeta {
                compile_ms: 13,
                target: String::new(),
            })
        );
        assert_eq!(
            parse_pack_meta(br#"{"compile_time_ms": 0.2}"#),
            Some(PackMeta {
                compile_ms: 1,
                target: String::new(),
            })
        );
        assert_eq!(
            parse_pack_meta(br#"{"target": "aarch64-unknown-linux-gnu"}"#),
            Some(PackMeta {
                compile_ms: 0,
                target: "aarch64-unknown-linux-gnu".into(),
            })
        );
        assert_eq!(parse_pack_meta(br#"{"compile_time_ms": 0}"#), None);
        assert_eq!(parse_pack_meta(br#"{"compile_time_ms": -5}"#), None);
        assert_eq!(
            parse_pack_meta(br#"{"compile_time_ms": "99", "target": "bad\ttarget"}"#),
            None
        );
        assert_eq!(parse_pack_meta(br#"{"other": 1}"#), None);
        assert_eq!(parse_pack_meta(b"not json"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(1_764_115_200), "2025-11-26");
    }

    #[test]
    fn pack_head_reads_meta_from_real_small_pack() {
        let meta = br#"{"crate_name":"serde","compile_time_ms":4321,"target":"x86_64-unknown-linux-gnu","files":["libserde.rlib"]}"#;
        let want = Some(PackMeta {
            compile_ms: 4321,
            target: "x86_64-unknown-linux-gnu".into(),
        });
        let pack = make_pack(&[
            ("meta.json", meta),
            ("libserde.rlib", b"ELF-artifact-bytes"),
        ]);
        assert_eq!(pack_meta_from_pack_head(&pack), want);

        // Leading `./meta.json` also works.
        let dot_pack = make_pack(&[("./meta.json", meta)]);
        assert_eq!(pack_meta_from_pack_head(&dot_pack), want);

        // Frame with Content_Checksum_flag set (plus 4 trailing checksum bytes) also works.
        let mut with_cksum = pack.clone();
        with_cksum[4] |= 0x04;
        with_cksum.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(pack_meta_from_pack_head(&with_cksum), want);

        // Reading via file helper respects body size and ignores any appended store trailer.
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("pack");
        let mut on_disk = pack.clone();
        on_disk.extend_from_slice(b"{\"key\":\"x\"}\x0b\0\0\0CCH1");
        std::fs::write(&path, &on_disk).unwrap();
        assert_eq!(pack_meta_from_pack_file(&path, pack.len() as u64), want);
    }

    #[test]
    fn pack_head_handles_large_multiblock_pack_within_256kb_cap() {
        // Build a pack whose compressed size is well over 256 KB (incompressible pseudo-random
        // payload after meta.json) and whose frame header declares a large window.
        let meta =
            br#"{"crate_name":"big","compile_time_ms":8765,"target":"aarch64-unknown-linux-gnu"}"#;
        let want = Some(PackMeta {
            compile_ms: 8765,
            target: "aarch64-unknown-linux-gnu".into(),
        });
        let mut big = vec![0u8; 400 * 1024];
        let mut state = 0x1234_5678_9abc_def0u64;
        for b in &mut big {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *b = (state >> 56) as u8;
        }
        let pack = make_pack(&[("meta.json", meta), ("libbig.rlib", &big)]);
        assert!(
            pack.len() > MAX_PACK_HEAD,
            "expected >256 KiB compressed pack, got {} bytes",
            pack.len()
        );
        // Only the first 256 KB are inspected; the first block already holds meta.json.
        assert_eq!(pack_meta_from_pack_head(&pack), want);
        assert_eq!(pack_meta_from_pack_head(&pack[..MAX_PACK_HEAD]), want);
        // Same multi-block head with an 8 MiB window descriptor and Content_Checksum_flag set
        // (matching streaming libzstd defaults): still extracts meta.json from block 0 alone.
        let mut head_8m = pack[..MAX_PACK_HEAD].to_vec();
        assert_eq!(head_8m[4] & 0x20, 0, "expected non-single-segment frame");
        head_8m[4] |= 0x04;
        head_8m[5] = 0x68; // windowLog = 10 + 13 = 23 (8 MiB)
        assert_eq!(pack_meta_from_pack_head(&head_8m), want);
    }

    #[test]
    fn pack_head_spans_multiple_small_blocks_when_needed() {
        // Construct a valid zstd frame split into two raw blocks: block 0 has only 600 bytes
        // (tar header + start of meta.json), block 1 has the rest of meta.json.
        let pad = "a".repeat(1200);
        let meta = format!(
            r#"{{"pad":"{pad}","compile_time_ms":2468,"target":"wasm32-unknown-unknown"}}"#
        );
        let tar = make_tar_typed(&[("meta.json", b'0', meta.as_bytes())]);
        let split = 600usize;
        let b0 = &tar[..split];
        let b1 = &tar[split..];

        let mut frame = Vec::new();
        frame.extend_from_slice(&ZSTD_MAGIC.to_le_bytes());
        frame.push(0x00); // FHD: non-single-segment, no checksum, no dict, no fcs
        frame.push(0x50); // Window_Descriptor: 1 MiB window (> decoded size!)
        // Block 0: last=0, type=Raw(0), size=b0.len()
        let h0 = (b0.len() as u32) << 3;
        frame.extend_from_slice(&h0.to_le_bytes()[..3]);
        frame.extend_from_slice(b0);
        // Block 1: last=1, type=Raw(0), size=b1.len()
        let h1 = ((b1.len() as u32) << 3) | 1;
        frame.extend_from_slice(&h1.to_le_bytes()[..3]);
        frame.extend_from_slice(b1);

        assert_eq!(
            pack_meta_from_pack_head(&frame),
            Some(PackMeta {
                compile_ms: 2468,
                target: "wasm32-unknown-unknown".into(),
            })
        );
    }

    #[test]
    fn pack_head_handles_cut_in_middle_of_block() {
        let pad = "x".repeat(4000);
        let meta = format!(r#"{{"pad":"{pad}","compile_time_ms":3333}}"#);
        let pack = make_pack(&[("meta.json", meta.as_bytes()), ("blob", b"payload")]);
        // Verify full pack works first.
        assert_eq!(
            pack_meta_from_pack_head(&pack),
            Some(PackMeta {
                compile_ms: 3333,
                target: String::new(),
            })
        );
        assert!(pack.len() > 40);

        // Cut in the middle of the compressed block.
        let cut = &pack[..pack.len() / 2];
        assert_eq!(pack_meta_from_pack_head(cut), None);
        // Cut inside the frame header and right after the block header.
        assert_eq!(pack_meta_from_pack_head(&pack[..5]), None);
        assert_eq!(pack_meta_from_pack_head(&pack[..9]), None);
    }

    #[test]
    fn pack_head_rejects_non_zstd() {
        assert_eq!(pack_meta_from_pack_head(b""), None);
        assert_eq!(
            pack_meta_from_pack_head(br#"{"compile_time_ms": 999}"#),
            None
        );
        let raw_tar = make_tar_typed(&[("meta.json", b'0', br#"{"compile_time_ms": 999}"#)]);
        assert_eq!(pack_meta_from_pack_head(&raw_tar), None);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&raw_tar).unwrap();
        let gz_bytes = gz.finish().unwrap();
        assert_eq!(pack_meta_from_pack_head(&gz_bytes), None);
    }

    #[test]
    fn pack_head_rejects_pack_whose_first_member_is_not_meta_json() {
        let meta = br#"{"compile_time_ms": 9999}"#;
        // First member is a build artifact, meta.json comes second.
        let pack = make_pack(&[("libserde.rlib", b"artifact"), ("meta.json", meta)]);
        assert_eq!(pack_meta_from_pack_head(&pack), None);

        // First member is a directory named meta.json, not a regular file.
        let dir_tar = make_tar_typed(&[("meta.json", b'5', b""), ("meta.json", b'0', meta)]);
        let dir_pack = ruzstd::encoding::compress_to_vec(
            &dir_tar[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        assert_eq!(pack_meta_from_pack_head(&dir_pack), None);
    }

    #[test]
    fn begin_pack_inspect_runs_once_per_day_on_disk_hits_and_always_on_force() {
        let d = tempfile::tempdir().unwrap();
        let day1 = 1_764_115_200; // 2025-11-26 00:00:00 UTC
        let day2 = day1 + 86400; // 2025-11-27 00:00:00 UTC
        let log = ReadLog::open("e", d.path()).unwrap();
        let key = "kache/trusted/artifacts/v3/packs/serde/k1.tar.zst";

        // First disk hit today claims inspection; second disk hit today does not.
        assert!(log.begin_pack_inspect(key, day1, false));
        assert!(!log.begin_pack_inspect(key, day1, false));
        // A write or fetch (force = true) always inspects again.
        assert!(log.begin_pack_inspect(key, day1, true));
        // Next UTC day rotates the report: disk hit inspects once again for the new day.
        assert!(log.begin_pack_inspect(key, day2, false));
        assert!(!log.begin_pack_inspect(key, day2, false));

        // If pack metadata is already known in today's report (e.g. from disk reload), skip.
        log.record_pack_meta(
            key,
            day2,
            &PackMeta {
                compile_ms: 1200,
                target: "x86_64-unknown-linux-gnu".into(),
            },
        );
        log.flush().unwrap();
        assert!(log.has_pack_meta(key));
        assert!(!log.begin_pack_inspect(key, day2, false));
    }
}
