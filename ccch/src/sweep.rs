//! The play on the store: one singleton run (a timer or a CronJob) that keeps the store bucket
//! inside its budget.
//!
//! Budget (charter A9), two modes. Fixed (`fixed_tib`): the bucket's budget is exactly that size
//! minus the barrier; nothing else is measured, no other bucket is listed. Shrinking (`allowance_tib`,
//! `cap_tib`, `floor_tib`): the bucket may use up to `cap`; it shrinks when the account's other
//! buckets need room, down to `floor`; the account's stored-bytes allowance (minus its barrier) wins
//! over the floor, with an alert.
//!
//! Order: each piece gets
//! `score = (1 / class.factor()) * (uses + expected_uses) * compile_ms / bytes`, lowest score
//! evicted first down to `hysteresis` under the budget. `uses` is a moving average that fades with
//! `half_life_days`; an unread piece gets `expected_uses` from its component and target, fading
//! with age since write. Never: `_ccch/`, protected prefixes, Nix data, the pinned publications.
//! Nothing used within the grace period, and nothing while an edge's report is late, unless the
//! allowance itself is at risk. A kache entry (manifest + pack) goes as a pair, manifest first, so
//! no reader sees a manifest without its pack.

use crate::backend::{Backend, ListEntry, MAX_DELETE_KEYS};
use crate::class::{Class, PUBLICATION_PINS, publication_group};
use crate::config::{Config, SweepMode};
use crate::metrics::Metrics;
use crate::readlog;
use anyhow::{Context, Result};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use time::macros::format_description;

const SUMMARY_KEY: &str = "_ccch/lastuse.tsv.gz";
const SUMMARY_V2_HEADER: &str = "# ccch-summary v2";
pub const SWEEPS_PREFIX: &str = "_ccch/sweeps/";
/// Shrinkage weight towards the overall average for components with few pieces.
const CRATE_PRIOR_K: f64 = 5.0;
/// Fallback compile cost when no piece anywhere has a known compile time: 1 ms per 1000 bytes.
const DEFAULT_MS_PER_BYTE: f64 = 1.0 / 1000.0;
/// Days of per-(edge, day) read deduplication state retained in the summary.
const COUNTED_KEEP_DAYS: i64 = 7;

const NO_OBJ: u32 = u32::MAX;
const NO_CRATE: u32 = u32::MAX;

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub usage: u64,
    pub others: u64,
    pub budget: u64,
    pub allowance_alert: bool,
    pub allowance_at_risk: bool,
    pub stale_edges: Vec<String>,
    pub evicted_objects: usize,
    pub evicted_bytes: u64,
    pub dry_run: bool,
}

/// Fades `count` from `from_ts` to `to_ts` (Unix seconds) with the given half-life in days.
pub fn fade(count: f64, from_ts: i64, to_ts: i64, half_life_days: f64) -> f64 {
    if count <= 0.0 || to_ts <= from_ts {
        return count.max(0.0);
    }
    let days = (to_ts - from_ts) as f64 / 86400.0;
    count * 0.5_f64.powf(days / half_life_days)
}

fn parse_day_unix(day: &str) -> Option<i64> {
    let f = format_description!("[year]-[month]-[day]");
    let d = time::Date::parse(day, &f).ok()?;
    Some(d.midnight().assume_utc().unix_timestamp())
}

fn clean_target(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.is_empty() || s.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        return None;
    }
    Some(s)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PieceState {
    /// Dense index inside `Summary`, used by `counted` so piece keys are not stored twice.
    id: u32,
    /// Known compile time in milliseconds, or 0 if unknown.
    pub compile_ms: u32,
    /// Interned target ID (0 = unknown; 1.. = 1-based index into `Summary::targets`).
    pub target: u16,
    /// True once at least one read has ever been recorded for this piece.
    pub ever_read: bool,
    /// Latest recorded read time in Unix seconds, or 0 if never read.
    pub last_use: i64,
    /// Fading read count worked out at `uses_at`.
    pub uses: f64,
    /// Unix seconds when `uses` was last worked out, or 0 if never read.
    pub uses_at: i64,
}

impl PieceState {
    fn add_reads(&mut self, delta: f64, at: i64, half_life_days: f64) {
        if delta <= 0.0 {
            return;
        }
        if !self.ever_read {
            self.uses = delta;
            self.uses_at = at;
            self.ever_read = true;
        } else if at >= self.uses_at {
            self.uses = fade(self.uses, self.uses_at, at, half_life_days) + delta;
            self.uses_at = at;
        } else {
            // Older report arriving out of order: fade its reads forward to `uses_at`.
            self.uses += fade(delta, at, self.uses_at, half_life_days);
        }
    }

    pub fn uses_at_time(&self, now: i64, half_life_days: f64) -> f64 {
        if !self.ever_read {
            return 0.0;
        }
        fade(self.uses, self.uses_at, now, half_life_days)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    /// State per piece, keyed by canonical piece key (`group_of`).
    pieces: HashMap<Box<str>, PieceState>,
    next_id: u32,
    /// Interned target strings (1-based IDs; 0 means unknown).
    targets: Vec<Box<str>>,
    /// Already-counted reads per `(edge, day)` keyed by `PieceState::id` so keys are stored once.
    counted: HashMap<(Box<str>, Box<str>), HashMap<u32, u32>>,
}

impl Summary {
    pub fn target_name(&self, id: u16) -> Option<&str> {
        id.checked_sub(1)
            .and_then(|i| self.targets.get(i as usize))
            .map(|s| s.as_ref())
    }

    fn intern_target(&mut self, target: &str) -> u16 {
        let Some(t) = clean_target(target) else {
            return 0;
        };
        if let Some(pos) = self.targets.iter().position(|s| s.as_ref() == t) {
            return (pos + 1) as u16;
        }
        let Ok(id) = u16::try_from(self.targets.len() + 1) else {
            return 0;
        };
        self.targets.push(t.into());
        id
    }

    /// Returns the state for the piece owning `key`, if any.
    pub fn get(&self, key: &str) -> Option<&PieceState> {
        let mut scratch = String::new();
        self.get_with_scratch(key, &mut scratch)
    }

    fn get_with_scratch(&self, key: &str, scratch: &mut String) -> Option<&PieceState> {
        let pkey = piece_key_str(key, scratch);
        self.pieces.get(pkey)
    }

    fn get_or_insert_piece(&mut self, pkey: &str) -> &mut PieceState {
        if !self.pieces.contains_key(pkey) {
            let id = self.next_id;
            self.next_id += 1;
            self.pieces.insert(
                pkey.into(),
                PieceState {
                    id,
                    ..PieceState::default()
                },
            );
        }
        self.pieces.get_mut(pkey).expect("just inserted")
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        writeln!(gz, "{SUMMARY_V2_HEADER}")?;
        for (i, t) in self.targets.iter().enumerate() {
            writeln!(gz, "T\t{}\t{t}", i + 1)?;
        }
        let mut pieces: Vec<(&str, &PieceState)> = self
            .pieces
            .iter()
            .filter(|(_, s)| s.ever_read || s.last_use > 0 || s.compile_ms > 0 || s.target > 0)
            .map(|(k, s)| (k.as_ref(), s))
            .collect();
        pieces.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut out_id = vec![NO_OBJ; self.next_id as usize];
        for (ord, (k, s)) in pieces.iter().enumerate() {
            out_id[s.id as usize] = ord as u32;
            writeln!(
                gz,
                "K\t{k}\t{}\t{}\t{}\t{}\t{}",
                s.last_use, s.uses, s.uses_at, s.compile_ms, s.target
            )?;
        }

        let mut sources: Vec<(&str, &str, &HashMap<u32, u32>)> = self
            .counted
            .iter()
            .map(|((e, d), m)| (e.as_ref(), d.as_ref(), m))
            .collect();
        sources.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for (edge, day, map) in sources {
            pairs.clear();
            for (&old_id, &reads) in map {
                if let Some(&oid) = out_id.get(old_id as usize)
                    && oid != NO_OBJ
                {
                    pairs.push((oid, reads));
                }
            }
            pairs.sort_unstable_by_key(|&(oid, _)| oid);
            for &(oid, reads) in &pairs {
                writeln!(gz, "C\t{edge}\t{day}\t{oid}\t{reads}")?;
            }
        }
        Ok(gz.finish()?)
    }

    pub fn decode(data: &[u8]) -> Result<Summary> {
        let mut reader = BufReader::new(GzDecoder::new(data));
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(Summary::default());
        }
        let first = line.trim_end_matches(['\r', '\n']);
        let mut out = Summary::default();
        if first == SUMMARY_V2_HEADER {
            let mut target_map: Vec<u16> = vec![0];
            let mut k_ids: Vec<u32> = Vec::new();
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 {
                    break;
                }
                let s = line.trim_end_matches(['\r', '\n']);
                if let Some(rest) = s.strip_prefix("T\t") {
                    if let Some((id_s, target)) = rest.split_once('\t')
                        && let Ok(fid) = id_s.parse::<usize>()
                        && fid > 0
                        && fid <= u16::MAX as usize
                    {
                        let internal = out.intern_target(target);
                        if target_map.len() <= fid {
                            target_map.resize(fid + 1, 0);
                        }
                        target_map[fid] = internal;
                    }
                } else if let Some(rest) = s.strip_prefix("K\t") {
                    if let Some((k, mut ps)) = parse_summary_key_line(rest) {
                        ps.target = target_map.get(ps.target as usize).copied().unwrap_or(0);
                        let id = out.next_id;
                        out.next_id += 1;
                        ps.id = id;
                        out.pieces.insert(k.into_boxed_str(), ps);
                        k_ids.push(id);
                    }
                } else if let Some(rest) = s.strip_prefix("C\t")
                    && let Some((edge, rest)) = rest.split_once('\t')
                    && let Some((day, rest)) = rest.split_once('\t')
                    && let Some((ord_s, reads_s)) = rest.rsplit_once('\t')
                    && let Ok(ord) = ord_s.parse::<usize>()
                    && let Ok(reads) = reads_s.parse::<u32>()
                    && let Some(&pid) = k_ids.get(ord)
                {
                    let key = (edge.into(), day.into());
                    out.counted.entry(key).or_default().insert(pid, reads);
                }
            }
        } else {
            // Old v1 summary: plain `key\tlast_use` lines with no header.
            let mut scratch = String::new();
            let mut add_v1 = |raw: &str| {
                if let Some((k, ts_s)) = raw.rsplit_once('\t')
                    && let Ok(ts) = ts_s.parse::<i64>()
                {
                    let pkey = piece_key_str(k, &mut scratch);
                    let ps = out.get_or_insert_piece(pkey);
                    ps.last_use = ps.last_use.max(ts);
                    ps.uses = 1.0;
                    ps.uses_at = ps.uses_at.max(ts);
                    ps.ever_read = true;
                }
            };
            add_v1(first);
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 {
                    break;
                }
                add_v1(line.trim_end_matches(['\r', '\n']));
            }
        }
        Ok(out)
    }

    /// Merges one edge's daily report into this summary, fading existing counts to the report's
    /// day without double-counting reads already merged from the same `(edge, day)`.
    pub fn merge_report(
        &mut self,
        edge: &str,
        day: &str,
        report: &[(String, readlog::Entry)],
        half_life_days: f64,
    ) {
        // Combine manifest and pack lines from the same report so one kache fetch counts as 1 read.
        struct ReportPiece<'a> {
            key: &'a str,
            last_use: i64,
            reads: u64,
            compile_ms: u64,
            target: &'a str,
        }
        let mut per_piece: HashMap<GroupKey<'_>, ReportPiece<'_>> = HashMap::new();
        for (key, rep) in report {
            let gk = group_key(key);
            per_piece
                .entry(gk)
                .and_modify(|p| {
                    if !is_manifest_key(key) {
                        p.key = key.as_str();
                    }
                    p.last_use = p.last_use.max(rep.last_use);
                    p.reads = p.reads.max(rep.reads);
                    p.compile_ms = p.compile_ms.max(rep.compile_ms);
                    if !rep.target.is_empty() {
                        p.target = rep.target.as_str();
                    }
                })
                .or_insert(ReportPiece {
                    key: key.as_str(),
                    last_use: rep.last_use,
                    reads: rep.reads,
                    compile_ms: rep.compile_ms,
                    target: rep.target.as_str(),
                });
        }

        let day_ts = parse_day_unix(day);
        let source_key: (Box<str>, Box<str>) = (edge.into(), day.into());
        let mut source_map = self.counted.remove(&source_key).unwrap_or_default();
        let mut scratch = String::new();
        for rp in per_piece.into_values() {
            if rp.reads == 0 && rp.last_use == 0 && rp.compile_ms == 0 && rp.target.is_empty() {
                continue;
            }
            let target_id = if rp.target.is_empty() {
                0
            } else {
                self.intern_target(rp.target)
            };
            let pkey = piece_key_str(rp.key, &mut scratch);
            let piece_id = self.get_or_insert_piece(pkey).id;
            let prev = source_map.get(&piece_id).copied().unwrap_or(0) as u64;
            let delta = rp.reads.saturating_sub(prev);
            if rp.reads > prev {
                source_map.insert(piece_id, rp.reads.min(u32::MAX as u64) as u32);
            }
            let ps = self.pieces.get_mut(pkey).expect("piece exists");
            if delta > 0 {
                let at = day_ts.unwrap_or(rp.last_use);
                ps.add_reads(delta as f64, at, half_life_days);
            }
            if rp.last_use > ps.last_use {
                ps.last_use = rp.last_use;
            }
            if rp.compile_ms > 0 {
                ps.compile_ms = rp.compile_ms.min(u32::MAX as u64) as u32;
            }
            if target_id > 0 {
                ps.target = target_id;
            }
        }
        if !source_map.is_empty() {
            self.counted.insert(source_key, source_map);
        }
    }

    /// Drops gone pieces, compacts piece and target IDs, and prunes old dedup entries.
    pub fn finish_sweep(
        &mut self,
        listing: &[ListEntry],
        deleted: &[(String, u64)],
        now: i64,
        keep_reports: &HashSet<(String, String)>,
    ) {
        let gone: HashSet<&str> = deleted.iter().map(|(k, _)| k.as_str()).collect();
        let mut alive = vec![false; self.next_id as usize];
        let mut scratch = String::new();
        for o in listing {
            if gone.contains(o.key.as_str()) {
                continue;
            }
            let pkey = piece_key_str(&o.key, &mut scratch);
            if let Some(ps) = self.pieces.get(pkey) {
                alive[ps.id as usize] = true;
            }
        }
        self.pieces.retain(|_, s| alive[s.id as usize]);

        let mut remap = vec![NO_OBJ; self.next_id as usize];
        let mut new_id = 0u32;
        for s in self.pieces.values_mut() {
            remap[s.id as usize] = new_id;
            s.id = new_id;
            new_id += 1;
        }
        self.next_id = new_id;

        let cutoff = readlog::date_of(now - COUNTED_KEEP_DAYS * 86400);
        self.counted.retain(|(edge, day), map| {
            if day.as_ref() < cutoff.as_str()
                && !keep_reports.contains(&(edge.to_string(), day.to_string()))
            {
                return false;
            }
            let mut next = HashMap::new();
            for (&old_id, &reads) in map.iter() {
                if let Some(&nid) = remap.get(old_id as usize)
                    && nid != NO_OBJ
                {
                    next.insert(nid, reads);
                }
            }
            *map = next;
            !map.is_empty()
        });

        // Compact unused targets so obsolete target triples do not linger forever.
        if !self.targets.is_empty() {
            let mut used = vec![false; self.targets.len() + 1];
            for s in self.pieces.values() {
                if (s.target as usize) < used.len() {
                    used[s.target as usize] = true;
                }
            }
            if used[1..].iter().any(|&u| !u) {
                let mut tmap = vec![0u16; self.targets.len() + 1];
                let mut new_targets = Vec::new();
                for (i, t) in self.targets.drain(..).enumerate() {
                    let old_tid = i + 1;
                    if used[old_tid] {
                        let new_tid = (new_targets.len() + 1) as u16;
                        tmap[old_tid] = new_tid;
                        new_targets.push(t);
                    }
                }
                self.targets = new_targets;
                for s in self.pieces.values_mut() {
                    s.target = tmap.get(s.target as usize).copied().unwrap_or(0);
                }
            }
        }
    }
}

fn parse_summary_key_line(rest: &str) -> Option<(String, PieceState)> {
    let (rest, target_s) = rest.rsplit_once('\t')?;
    let (rest, ms_s) = rest.rsplit_once('\t')?;
    let (rest, uses_at_s) = rest.rsplit_once('\t')?;
    let (rest, uses_s) = rest.rsplit_once('\t')?;
    let (k, last_use_s) = rest.rsplit_once('\t')?;
    let uses = uses_s
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let uses_at: i64 = uses_at_s.parse().ok()?;
    let last_use: i64 = last_use_s.parse().ok()?;
    let compile_ms: u32 = ms_s.parse().ok()?;
    let target: u16 = target_s.parse().ok()?;
    let ever_read = uses_at != 0 || uses > 0.0 || last_use != 0;
    Some((
        k.to_string(),
        PieceState {
            id: 0,
            compile_ms,
            target,
            ever_read,
            last_use,
            uses,
            uses_at,
        },
    ))
}

/// The budget from the account's numbers. Returns (budget, alert).
pub fn budget(allowance: f64, barrier: u64, others: u64, cap: f64, floor: f64) -> (u64, bool) {
    let room = allowance - barrier as f64 - others as f64;
    if room >= floor {
        (room.min(cap) as u64, false)
    } else {
        (room.max(0.0) as u64, true)
    }
}

/// Fixed mode: the budget is the fixed size minus the barrier (of the fixed size). "At risk" means
/// usage above that budget; there is no allowance alert, as there is no floor to fall under.
pub fn fixed_budget(tib: f64, barrier: &crate::config::Barrier, usage: u64) -> (u64, bool) {
    let size = tib * crate::TIB;
    let budget = (size - barrier.bytes(size as u64) as f64).max(0.0) as u64;
    (budget, usage > budget)
}

/// Budget and risk for a run. `others` measures the account's other buckets and is called only in
/// shrinking mode. Returns (others, budget, alert, at_risk).
pub async fn resolve_budget(
    mode: SweepMode,
    barrier: &crate::config::Barrier,
    usage: u64,
    others: impl AsyncFnOnce() -> Result<u64>,
) -> Result<(u64, u64, bool, bool)> {
    match mode {
        SweepMode::Fixed { tib } => {
            let (b, risk) = fixed_budget(tib, barrier, usage);
            Ok((0, b, false, risk))
        }
        SweepMode::Shrinking {
            allowance_tib,
            cap_tib,
            floor_tib,
        } => {
            let others = others().await?;
            let allowance = allowance_tib * crate::TIB;
            let bar = barrier.bytes(allowance as u64);
            let (b, alert) = budget(
                allowance,
                bar,
                others,
                cap_tib * crate::TIB,
                floor_tib * crate::TIB,
            );
            let risk = (usage + others + bar) as f64 > allowance;
            Ok((others, b, alert, risk))
        }
    }
}

/// True if `key` is a kache v3 manifest (`.../v3/manifests/<crate>/<key>.json`).
pub fn is_manifest_key(key: &str) -> bool {
    key.contains("/v3/manifests/") && key.ends_with(".json")
}

/// Zero-allocation grouping key borrowing directly from a store key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GroupKey<'a> {
    Kache(&'a str, &'a str),
    Single(&'a str),
}

fn group_key(key: &str) -> GroupKey<'_> {
    if is_manifest_key(key)
        && let Some((pre, rest)) = key.split_once("/v3/manifests/")
    {
        return GroupKey::Kache(pre, rest.strip_suffix(".json").unwrap_or(rest));
    }
    if readlog::is_pack_key(key)
        && let Some((pre, rest)) = key.split_once("/v3/packs/")
    {
        return GroupKey::Kache(pre, rest.strip_suffix(".tar.zst").unwrap_or(rest));
    }
    GroupKey::Single(key)
}

/// Canonical piece key string, reusing `scratch` only for kache manifests.
fn piece_key_str<'a>(key: &'a str, scratch: &'a mut String) -> &'a str {
    if is_manifest_key(key)
        && let Some((pre, rest)) = key.split_once("/v3/manifests/")
    {
        scratch.clear();
        scratch.push_str(pre);
        scratch.push_str("/v3/packs/");
        scratch.push_str(rest.strip_suffix(".json").unwrap_or(rest));
        return scratch.as_str();
    }
    if readlog::is_pack_key(key) {
        return key.strip_suffix(".tar.zst").unwrap_or(key);
    }
    key
}

/// The group an object belongs to: a kache entry's manifest and pack share one.
pub fn group_of(key: &str) -> String {
    let mut scratch = String::new();
    piece_key_str(key, &mut scratch).to_string()
}

/// The crate name of a kache key: the path part after `/v3/manifests/` or `/v3/packs/`.
pub fn crate_of(key: &str) -> Option<&str> {
    let rest = key
        .split_once("/v3/manifests/")
        .or_else(|| key.split_once("/v3/packs/"))
        .map(|(_, r)| r)?;
    let (name, _) = rest.split_once('/')?;
    (!name.is_empty()).then_some(name)
}

fn class_idx(c: Class) -> usize {
    match c {
        Class::Publication => 0,
        Class::BuildTrusted => 1,
        Class::BuildCi => 2,
        Class::Nix => 3,
        Class::PullThrough => 4,
    }
}

fn median(mut vals: Vec<f64>) -> Option<f64> {
    let len = vals.len();
    if len == 0 {
        return None;
    }
    let mid = len / 2;
    let (left, &mut upper, _) = vals.select_nth_unstable_by(mid, f64::total_cmp);
    if len % 2 == 1 {
        Some(upper)
    } else {
        let lower = left.iter().copied().max_by(f64::total_cmp)?;
        Some(0.5 * (lower + upper))
    }
}

/// Compact per-piece state during scoring (56 bytes, no per-piece heap allocations).
struct Group {
    bytes: u64,
    last_use: i64,
    written: i64,
    uses: f64,
    first_obj: u32,
    second_obj: u32,
    compile_ms: u32,
    crate_id: u32,
    target: u16,
    bucket_idx: u16,
    class: Class,
    has_reads: bool,
    pinned: bool,
}

/// Eviction order for one listing. Returns `(key, size)` pairs in deletion order, manifests before
/// packs per piece.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    cfg: &Config,
    objects: &[ListEntry],
    state: &Summary,
    need: u64,
    now: i64,
    grace: i64,
    half_life_days: f64,
    allowance_at_risk: bool,
    protect: &[String],
) -> Vec<(String, u64)> {
    let mut groups: Vec<Group> = Vec::new();
    let mut group_index: HashMap<GroupKey<'_>, u32> = HashMap::new();
    let mut extra_members: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut crate_ids: HashMap<&str, u32> = HashMap::new();
    let mut crate_count = 0u32;

    for (obj_idx, o) in objects.iter().enumerate() {
        if o.key.starts_with("_ccch/") || protect.iter().any(|p| o.key.starts_with(p.as_str())) {
            continue;
        }
        let Some((bucket_idx, bucket)) = cfg
            .buckets
            .iter()
            .enumerate()
            .find(|(_, b)| o.key.starts_with(&b.prefix))
        else {
            continue;
        };
        if !bucket.class.sweepable() {
            continue;
        }
        let obj_u32 = obj_idx as u32;
        let gk = group_key(&o.key);
        if let Some(&gi) = group_index.get(&gk) {
            let g = &mut groups[gi as usize];
            if g.second_obj == NO_OBJ {
                g.second_obj = obj_u32;
            } else {
                extra_members.entry(gi).or_default().push(obj_u32);
            }
            g.bytes += o.size;
            g.last_use = g.last_use.max(o.last_modified);
            g.written = g.written.max(o.last_modified);
        } else {
            let crate_id = match crate_of(&o.key) {
                Some(name) => *crate_ids.entry(name).or_insert_with(|| {
                    let id = crate_count;
                    crate_count += 1;
                    id
                }),
                None => NO_CRATE,
            };
            let gi = groups.len() as u32;
            groups.push(Group {
                bytes: o.size,
                last_use: o.last_modified,
                written: o.last_modified,
                uses: 0.0,
                first_obj: obj_u32,
                second_obj: NO_OBJ,
                compile_ms: 0,
                crate_id,
                target: 0,
                bucket_idx: bucket_idx as u16,
                class: bucket.class,
                has_reads: false,
                pinned: false,
            });
            group_index.insert(gk, gi);
        }
    }
    drop(group_index);
    drop(crate_ids);

    // Attach summary state once per piece. Prefer a non-manifest member key to avoid formatting.
    let mut scratch = String::new();
    for g in &mut groups {
        let rep_key =
            if g.second_obj != NO_OBJ && is_manifest_key(&objects[g.first_obj as usize].key) {
                objects[g.second_obj as usize].key.as_str()
            } else {
                objects[g.first_obj as usize].key.as_str()
            };
        if let Some(ps) = state.get_with_scratch(rep_key, &mut scratch) {
            g.last_use = g.last_use.max(ps.last_use);
            g.has_reads = ps.ever_read;
            g.uses = ps.uses_at_time(now, half_life_days);
            g.compile_ms = ps.compile_ms;
            g.target = ps.target;
        }
    }

    // Pins: the newest PUBLICATION_PINS pieces per publication.
    let mut pubs: HashMap<(u16, &str), Vec<(i64, u32)>> = HashMap::new();
    for (i, g) in groups.iter().enumerate() {
        if g.class == Class::Publication {
            let prefix_len = cfg.buckets[g.bucket_idx as usize].prefix.len();
            let key = objects[g.first_obj as usize].key.as_str();
            let pg = publication_group(&key[prefix_len..]);
            pubs.entry((g.bucket_idx, pg))
                .or_default()
                .push((g.written, i as u32));
        }
    }
    for (_, mut v) in pubs {
        v.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                objects[groups[a.1 as usize].first_obj as usize]
                    .key
                    .cmp(&objects[groups[b.1 as usize].first_obj as usize].key)
            })
        });
        for (_, i) in v.into_iter().take(PUBLICATION_PINS) {
            groups[i as usize].pinned = true;
        }
    }

    // Component+target averages, component-only fallbacks, bucket stats, and class ms/byte medians.
    let mut ct_stats: HashMap<(u32, u16), (f64, u32)> = HashMap::new();
    let mut crate_stats: Vec<(f64, u32)> = vec![(0.0, 0); crate_count as usize];
    let mut bucket_stats: Vec<(f64, u32)> = vec![(0.0, 0); cfg.buckets.len()];
    let mut total_uses = 0.0_f64;
    let total_pieces = groups.len() as u32;
    let mut class_rates: [Vec<f64>; 5] = Default::default();

    for g in &groups {
        total_uses += g.uses;
        let bs = &mut bucket_stats[g.bucket_idx as usize];
        bs.0 += g.uses;
        bs.1 += 1;
        if g.crate_id != NO_CRATE {
            let cs = &mut crate_stats[g.crate_id as usize];
            cs.0 += g.uses;
            cs.1 += 1;
            if g.target != 0 {
                let ct = ct_stats.entry((g.crate_id, g.target)).or_insert((0.0, 0));
                ct.0 += g.uses;
                ct.1 += 1;
            }
        }
        if g.compile_ms > 0 && g.bytes > 0 {
            class_rates[class_idx(g.class)].push(g.compile_ms as f64 / g.bytes as f64);
        }
    }

    let mut class_median: [Option<f64>; 5] = [None; 5];
    let need_all_median = class_rates.iter().any(Vec::is_empty);
    let all_median = if need_all_median {
        let total_len: usize = class_rates.iter().map(Vec::len).sum();
        let mut all = Vec::with_capacity(total_len);
        for v in &class_rates {
            all.extend_from_slice(v);
        }
        median(all)
    } else {
        None
    };
    for (i, v) in class_rates.into_iter().enumerate() {
        class_median[i] = median(v);
    }

    let global_avg = if total_pieces > 0 {
        total_uses / total_pieces as f64
    } else {
        0.0
    };

    struct Scored {
        idx: u32,
        score: f64,
        worth_per_use: f64,
        last_use: i64,
    }
    // Stage 0: outside grace; stage 1: inside grace (only used when allowance is at risk).
    let mut stages: [Vec<Scored>; 2] = [Vec::new(), Vec::new()];
    for (i, g) in groups.iter().enumerate() {
        if g.pinned {
            continue;
        }
        let in_grace = now - g.last_use < grace;
        if in_grace && !allowance_at_risk {
            continue;
        }
        let effective_uses = if g.has_reads {
            g.uses
        } else {
            // Cold-start: before any reads exist anywhere, use 1.0 so age, compile_ms/bytes,
            // and class worth factors still order pieces.
            let base = if total_uses == 0.0 {
                1.0
            } else if g.crate_id != NO_CRATE {
                let (sum, count) = if g.target != 0 {
                    ct_stats[&(g.crate_id, g.target)]
                } else {
                    crate_stats[g.crate_id as usize]
                };
                (sum + CRATE_PRIOR_K * global_avg) / (count as f64 + CRATE_PRIOR_K)
            } else {
                let (sum, count) = bucket_stats[g.bucket_idx as usize];
                (sum + CRATE_PRIOR_K * global_avg) / (count as f64 + CRATE_PRIOR_K)
            };
            fade(base, g.written, now, half_life_days)
        };
        let compile_ms = if g.compile_ms > 0 {
            g.compile_ms as f64
        } else {
            let rate = class_median[class_idx(g.class)]
                .or(all_median)
                .unwrap_or(DEFAULT_MS_PER_BYTE);
            rate * g.bytes as f64
        };
        let worth_per_use = (1.0 / g.class.factor()) * compile_ms / g.bytes.max(1) as f64;
        let score = effective_uses * worth_per_use;
        stages[usize::from(in_grace)].push(Scored {
            idx: i as u32,
            score,
            worth_per_use,
            last_use: g.last_use,
        });
    }
    drop(ct_stats);
    drop(crate_stats);
    drop(bucket_stats);

    let mut evict = Vec::new();
    let mut freed = 0u64;
    let mut member_buf: Vec<(&str, u64)> = Vec::with_capacity(4);
    for mut stage in stages {
        stage.sort_unstable_by(|a, b| {
            a.score
                .total_cmp(&b.score)
                .then_with(|| a.worth_per_use.total_cmp(&b.worth_per_use))
                .then_with(|| a.last_use.cmp(&b.last_use))
                .then_with(|| {
                    objects[groups[a.idx as usize].first_obj as usize]
                        .key
                        .cmp(&objects[groups[b.idx as usize].first_obj as usize].key)
                })
        });
        for s in stage {
            if freed >= need {
                return evict;
            }
            let g = &groups[s.idx as usize];
            member_buf.clear();
            let o1 = &objects[g.first_obj as usize];
            member_buf.push((o1.key.as_str(), o1.size));
            if g.second_obj != NO_OBJ {
                let o2 = &objects[g.second_obj as usize];
                member_buf.push((o2.key.as_str(), o2.size));
                if let Some(extra) = extra_members.get(&s.idx) {
                    for &oi in extra {
                        let ox = &objects[oi as usize];
                        member_buf.push((ox.key.as_str(), ox.size));
                    }
                }
            }
            // Manifests first, then packs.
            member_buf.sort_unstable_by(|a, b| {
                (!is_manifest_key(a.0))
                    .cmp(&(!is_manifest_key(b.0)))
                    .then_with(|| a.0.cmp(b.0))
            });
            for &(k, sz) in &member_buf {
                evict.push((k.to_string(), sz));
            }
            freed += g.bytes;
        }
    }
    evict
}

/// Deletes `order` in batches of up to 1000, sending each batch's manifests before its packs.
pub async fn delete_evicted(
    backend: &Backend,
    order: &[(String, u64)],
    dry_run: bool,
) -> Result<Vec<(String, u64)>> {
    if dry_run {
        return Ok(order.to_vec());
    }
    let mut deleter = backend.deleter();
    let mut deleted = Vec::new();
    let mut failed_manifest_groups: HashSet<String> = HashSet::new();
    for chunk in order.chunks(MAX_DELETE_KEYS) {
        let mut manifests: Vec<(&str, u64)> = Vec::new();
        let mut rest: Vec<(&str, u64)> = Vec::new();
        for (k, s) in chunk {
            if is_manifest_key(k) {
                manifests.push((k.as_str(), *s));
            } else {
                rest.push((k.as_str(), *s));
            }
        }
        if !manifests.is_empty() {
            let mkeys: Vec<String> = manifests.iter().map(|(k, _)| (*k).to_string()).collect();
            let failed: HashSet<String> = deleter.delete_batch(&mkeys).await?.into_iter().collect();
            for (k, s) in manifests {
                if failed.contains(k) {
                    failed_manifest_groups.insert(group_of(k));
                } else {
                    deleted.push((k.to_string(), s));
                }
            }
        }
        if !rest.is_empty() {
            let ritems: Vec<(&str, u64)> = rest
                .into_iter()
                .filter(|(k, _)| !failed_manifest_groups.contains(&group_of(k)))
                .collect();
            if !ritems.is_empty() {
                let rkeys: Vec<String> = ritems.iter().map(|(k, _)| (*k).to_string()).collect();
                let failed: HashSet<String> =
                    deleter.delete_batch(&rkeys).await?.into_iter().collect();
                for (k, s) in ritems {
                    if !failed.contains(k) {
                        deleted.push((k.to_string(), s));
                    }
                }
            }
        }
    }
    Ok(deleted)
}

async fn load_summary(
    backend: &Backend,
    listing: &[ListEntry],
    edges: &[String],
    stale_secs: i64,
    half_life_days: f64,
    now: i64,
) -> Result<(Summary, Vec<String>, HashSet<(String, String)>)> {
    let mut summary = Summary::default();
    let summary_lm = listing
        .iter()
        .find(|o| o.key == SUMMARY_KEY)
        .map(|o| o.last_modified)
        .unwrap_or(0);
    if summary_lm > 0
        && let Some(data) = backend.get_bytes(SUMMARY_KEY).await?
    {
        summary = Summary::decode(&data).context("reading the sweep summary")?;
    }
    let mut newest: HashMap<String, i64> = HashMap::new();
    let mut keep_reports: HashSet<(String, String)> = HashSet::new();
    let mut to_merge: Vec<(&str, &str, &str)> = Vec::new();
    for o in listing
        .iter()
        .filter(|o| o.key.starts_with(readlog::STORE_PREFIX))
    {
        let rest = &o.key[readlog::STORE_PREFIX.len()..];
        let (edge, file) = match rest.split_once('/') {
            Some((e, f)) => (e, f),
            None => (rest, ""),
        };
        let day = file.strip_suffix(".tsv.gz").unwrap_or(file);
        let e = newest.entry(edge.to_string()).or_insert(0);
        *e = (*e).max(o.last_modified);
        if o.last_modified + 86400 >= now {
            keep_reports.insert((edge.to_string(), day.to_string()));
        }
        // Reports written since (a day before) the summary are merged again: today's report grows.
        if o.last_modified + 86400 >= summary_lm {
            to_merge.push((day, edge, o.key.as_str()));
        }
    }
    to_merge.sort_unstable();
    for (day, edge, key) in to_merge {
        if let Some(data) = backend.get_bytes(key).await? {
            let entries = readlog::decode(&data).unwrap_or_default();
            summary.merge_report(edge, day, &entries, half_life_days);
        }
    }
    let stale = edges
        .iter()
        .filter(|e| newest.get(*e).is_none_or(|t| now - t > stale_secs))
        .cloned()
        .collect();
    Ok((summary, stale, keep_reports))
}

pub async fn run(
    cfg: &Config,
    backend: &Backend,
    dry_run: bool,
    metrics: &Metrics,
) -> Result<Report> {
    let sc = cfg
        .sweep
        .as_ref()
        .context("the configuration has no [sweep] section")?;
    let now = crate::now_unix();
    let listing = backend
        .list_all("")
        .await
        .context("listing the store bucket")?;
    let usage: u64 = listing.iter().map(|o| o.size).sum();
    let (others, budget_bytes, alert, at_risk) =
        resolve_budget(sc.mode()?, &sc.barrier, usage, async || {
            let mut others = 0u64;
            for b in backend
                .list_buckets()
                .await
                .context("listing the account's buckets")?
            {
                if b != backend.bucket() {
                    others += backend
                        .for_bucket(&b)
                        .list_all("")
                        .await
                        .with_context(|| format!("listing bucket {b}"))?
                        .iter()
                        .map(|o| o.size)
                        .sum::<u64>();
                }
            }
            Ok(others)
        })
        .await?;
    let (mut summary, stale, keep_reports) = load_summary(
        backend,
        &listing,
        &sc.edges,
        sc.report_stale_hours * 3600,
        sc.half_life_days,
        now,
    )
    .await?;
    // The figure must never keep the sweeper from its work.
    if let Err(e) = crate::figure::run(backend, &listing, now, metrics, dry_run).await {
        tracing::warn!("the daily figure could not be worked out: {e:#}");
    }
    let mut report = Report {
        usage,
        others,
        budget: budget_bytes,
        allowance_alert: alert,
        allowance_at_risk: at_risk,
        stale_edges: stale.clone(),
        dry_run,
        ..Default::default()
    };

    let mut deleted: Vec<(String, u64)> = Vec::new();
    if usage > budget_bytes && (stale.is_empty() || at_risk) {
        let need = usage - (budget_bytes as f64 * (1.0 - sc.hysteresis)) as u64;
        let order = decide(
            cfg,
            &listing,
            &summary,
            need,
            now,
            sc.grace_hours * 3600,
            sc.half_life_days,
            at_risk,
            &sc.protect_prefixes,
        );
        deleted = delete_evicted(backend, &order, dry_run).await?;
        let mut lines = String::new();
        for (k, s) in &deleted {
            // the compile time is what is lost if somebody asks for the piece again (figure.rs)
            let ms = summary.get(k).map_or(0, |p| p.compile_ms);
            lines.push_str(&format!("{k}\t{s}\t{ms}\n"));
        }
        report.evicted_objects = deleted.len();
        report.evicted_bytes = deleted.iter().map(|(_, s)| s).sum();
        if !dry_run && !deleted.is_empty() {
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(lines.as_bytes())?;
            backend
                .put_bytes(
                    &format!(
                        "{SWEEPS_PREFIX}{}.tsv.gz",
                        readlog::date_of(now) + &format!("-{now}")
                    ),
                    gz.finish()?,
                    Some("application/gzip"),
                )
                .await?;
        }
    } else if usage > budget_bytes {
        tracing::warn!(
            ?stale,
            "over budget, but read reports are late: no eviction by age this run"
        );
    }

    // Keep the summary to pieces that still exist and prune old dedup entries.
    if !dry_run {
        summary.finish_sweep(&listing, &deleted, now, &keep_reports);
        backend
            .put_bytes(SUMMARY_KEY, summary.encode()?, Some("application/gzip"))
            .await?;
    }

    metrics.set(
        "ccch_store_usage_bytes",
        (usage - report.evicted_bytes) as f64,
    );
    // The names observability reads (used / share): used after this run's eviction, the budget, the end of the run.
    metrics.set(
        "ccch_store_used_bytes",
        (usage - report.evicted_bytes) as f64,
    );
    metrics.set("ccch_sweep_end_timestamp_seconds", crate::now_unix() as f64);
    metrics.set("ccch_store_others_bytes", others as f64);
    metrics.set("ccch_store_budget_bytes", budget_bytes as f64);
    metrics.set("ccch_store_allowance_alert", if alert { 1.0 } else { 0.0 });
    metrics.set(
        "ccch_store_allowance_at_risk",
        if at_risk { 1.0 } else { 0.0 },
    );
    metrics.set("ccch_sweep_stale_edges", stale.len() as f64);
    metrics.set("ccch_sweep_evicted_bytes", report.evicted_bytes as f64);
    metrics.set("ccch_sweep_timestamp_seconds", now as f64);
    metrics.write();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_HALF_LIFE_DAYS as HL;

    fn cfg() -> Config {
        toml::from_str(
            r#"
edge_id = "t"
store_dir = "/s"
spool_dir = "/p"
[backend]
endpoint = "https://x"
region = "r"
bucket = "cache"
credentials_file = "/c"
[barrier]
relative = 0.05
absolute_gib = 100
[[bucket]]
name = "kache-trusted"
prefix = "kache/trusted/"
class = "build-trusted"
[[bucket]]
name = "kache-ci"
prefix = "kache/ci/"
class = "build-ci"
[[bucket]]
name = "geo"
prefix = "geo/"
class = "publication"
[[bucket]]
name = "nix"
prefix = "nix/"
class = "nix"
"#,
        )
        .unwrap()
    }

    fn o(key: &str, size: u64, lm: i64) -> ListEntry {
        ListEntry {
            key: key.into(),
            size,
            last_modified: lm,
        }
    }

    fn rep_entry(last_use: i64, reads: u64, compile_ms: u64, target: &str) -> readlog::Entry {
        readlog::Entry {
            last_use,
            reads,
            compile_ms,
            target: target.to_string(),
        }
    }

    const D: i64 = 86400;

    #[test]
    fn budget_rules() {
        let t = crate::TIB;
        let barrier = (100.0 * crate::GIB) as u64;
        // Plenty of room: the cap.
        let (b, a) = budget(3.0 * t, barrier, (0.5 * t) as u64, 1.5 * t, 1.0 * t);
        assert_eq!((b, a), ((1.5 * t) as u64, false));
        // Others grow: shrink towards the floor.
        let (b, a) = budget(3.0 * t, barrier, (1.7 * t) as u64, 1.5 * t, 1.0 * t);
        assert!(!a && b < (1.5 * t) as u64 && b >= (1.0 * t) as u64);
        // Below the floor: the allowance wins, with an alert.
        let (b, a) = budget(3.0 * t, barrier, (2.5 * t) as u64, 1.5 * t, 1.0 * t);
        assert!(a && b < (1.0 * t) as u64);
    }

    fn bar() -> crate::config::Barrier {
        crate::config::Barrier {
            relative: 0.05,
            absolute_gib: 100.0,
        }
    }

    #[tokio::test]
    async fn fixed_mode_never_lists_other_buckets() {
        let (others, budget, alert, risk) = resolve_budget(
            SweepMode::Fixed { tib: 0.5 },
            &bar(),
            466_468_704_270,
            async || -> Result<u64> { panic!("fixed mode must not measure other buckets") },
        )
        .await
        .unwrap();
        // 0.5 TiB: 5 % = 25.6 GiB is lower than 100 GiB, so the budget is 486.4 GiB.
        assert_eq!(others, 0);
        assert!(budget.abs_diff((486.4 * crate::GIB) as u64) <= 1);
        assert!(!alert && !risk);
    }

    #[test]
    fn fixed_budget_value_and_eviction_threshold() {
        // 2 TiB: 5 % = 102.4 GiB, the absolute 100 GiB applies.
        let (b, _) = fixed_budget(2.0, &bar(), 0);
        assert_eq!(b, ((2.0 * crate::TIB) - 100.0 * crate::GIB) as u64);
        // Eviction (and "at risk") starts exactly above the budget, not at it.
        assert_eq!(fixed_budget(2.0, &bar(), b), (b, false));
        assert_eq!(fixed_budget(2.0, &bar(), b + 1), (b, true));
    }

    #[tokio::test]
    async fn shrinking_mode_still_measures_others() {
        let t = crate::TIB;
        let m = SweepMode::Shrinking {
            allowance_tib: 3.0,
            cap_tib: 1.5,
            floor_tib: 1.0,
        };
        let (others, b, alert, _) = resolve_budget(m, &bar(), 0, async || Ok((0.5 * t) as u64))
            .await
            .unwrap();
        assert_eq!(
            (others, b, alert),
            ((0.5 * t) as u64, (1.5 * t) as u64, false)
        );
    }

    #[test]
    fn kache_pairs_go_together_manifest_first() {
        assert_eq!(
            group_of("kache/trusted/artifacts/v3/manifests/serde/k1.json"),
            "kache/trusted/artifacts/v3/packs/serde/k1"
        );
        assert_eq!(
            group_of("kache/trusted/artifacts/v3/packs/serde/k1.tar.zst"),
            "kache/trusted/artifacts/v3/packs/serde/k1"
        );
        let now = 100 * D;
        let objs = vec![
            o(
                "kache/trusted/artifacts/v3/packs/serde/k1.tar.zst",
                100,
                now - 40 * D,
            ),
            o(
                "kache/trusted/artifacts/v3/manifests/serde/k1.json",
                1,
                now - 40 * D,
            ),
            o(
                "kache/trusted/artifacts/v3/packs/serde/k2.tar.zst",
                100,
                now - 5 * D,
            ),
        ];
        let order = decide(
            &cfg(),
            &objs,
            &Summary::default(),
            50,
            now,
            D,
            HL,
            false,
            &[],
        );
        let keys: Vec<&str> = order.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "kache/trusted/artifacts/v3/manifests/serde/k1.json",
                "kache/trusted/artifacts/v3/packs/serde/k1.tar.zst"
            ]
        );
    }

    #[test]
    fn reported_reads_protect_old_writes() {
        let now = 100 * D;
        let objs = vec![
            o("kache/trusted/a", 10, now - 60 * D),
            o("kache/trusted/b", 10, now - 30 * D),
        ];
        let mut state = Summary::default();
        state.merge_report(
            "e",
            &readlog::date_of(now - 2 * D),
            &[("kache/trusted/a".into(), rep_entry(now - 2 * D, 1, 0, ""))],
            HL,
        );
        let order = decide(&cfg(), &objs, &state, 5, now, D, HL, false, &[]);
        assert_eq!(order[0].0, "kache/trusted/b");
    }

    #[test]
    fn ci_ages_twice_as_fast_and_nix_never_goes() {
        let now = 100 * D;
        let objs = vec![
            o("kache/trusted/a", 10, now - 30 * D), // worth factor 1.0
            o("kache/ci/b", 10, now - 25 * D),      // worth factor 0.5 (beats 5 days newer)
            o("nix/c", 10, now - 90 * D),           // never
        ];
        let order = decide(
            &cfg(),
            &objs,
            &Summary::default(),
            1000,
            now,
            D,
            HL,
            false,
            &[],
        );
        let keys: Vec<&str> = order.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["kache/ci/b", "kache/trusted/a"]);
    }

    #[test]
    fn grace_and_pins() {
        let now = 100 * D;
        let objs = vec![
            o("geo/motis/1.tar.zst", 10, now - 30 * D),
            o("geo/motis/2.tar.zst", 10, now - 20 * D),
            o("geo/motis/3.tar.zst", 10, now - 10 * D),
            o("kache/trusted/young", 10, now - 3600),
        ];
        // Not at risk: the young one stays, the two newest bundles are pinned.
        let order = decide(
            &cfg(),
            &objs,
            &Summary::default(),
            1000,
            now,
            D,
            HL,
            false,
            &[],
        );
        assert_eq!(
            order.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            vec!["geo/motis/1.tar.zst"]
        );
        // At risk: the young one may go too; pins still never.
        let order = decide(
            &cfg(),
            &objs,
            &Summary::default(),
            1000,
            now,
            D,
            HL,
            true,
            &[],
        );
        assert_eq!(order.len(), 2);
        assert!(
            order
                .iter()
                .all(|(k, _)| k != "geo/motis/2.tar.zst" && k != "geo/motis/3.tar.zst")
        );
    }

    #[test]
    fn unknown_and_internal_prefixes_are_never_deleted() {
        let now = 100 * D;
        let objs = vec![
            o("_ccch/lastuse.tsv.gz", 10, 0),
            o("other/x", 10, 0),
            o("kache/trusted/p", 10, 0),
        ];
        let order = decide(
            &cfg(),
            &objs,
            &Summary::default(),
            1000,
            now,
            D,
            HL,
            true,
            &["kache/trusted/p".to_string()],
        );
        assert!(order.is_empty());
    }

    #[test]
    fn frequent_small_slow_piece_outlives_recent_large_fast_piece() {
        let now = 100 * D;
        let m_small = "kache/trusted/artifacts/v3/manifests/serde/small.json";
        let p_small = "kache/trusted/artifacts/v3/packs/serde/small.tar.zst";
        let m_large = "kache/trusted/artifacts/v3/manifests/serde/large.json";
        let p_large = "kache/trusted/artifacts/v3/packs/serde/large.tar.zst";
        let objs = vec![
            o(m_small, 100, now - 40 * D),
            o(p_small, 900, now - 40 * D), // 1,000 B, older
            o(m_large, 100, now - 2 * D),
            o(p_large, 999_900, now - 2 * D), // 1,000,000 B, used much later
        ];
        let mut state = Summary::default();
        state.merge_report(
            "e",
            &readlog::date_of(now - 30 * D),
            &[(p_small.into(), rep_entry(now - 30 * D, 20, 10_000, ""))],
            HL,
        );
        state.merge_report(
            "e",
            &readlog::date_of(now - 2 * D),
            &[(p_large.into(), rep_entry(now - 2 * D, 1, 500, ""))],
            HL,
        );
        let evict = decide(&cfg(), &objs, &state, 500_000, now, D, HL, false, &[]);
        let keys: Vec<&str> = evict.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec![m_large, p_large]);
    }

    #[test]
    fn old_heavy_reads_lose_to_recent_light_reads() {
        let now = 100 * D;
        let stale_heavy = "kache/trusted/artifacts/v3/packs/serde/stale.tar.zst";
        let fresh_light = "kache/trusted/artifacts/v3/packs/serde/fresh.tar.zst";
        let objs = vec![
            o(stale_heavy, 1000, now - 40 * D),
            o(fresh_light, 1000, now - 10 * D),
        ];
        let mut state = Summary::default();
        // 40 reads a month ago (~2.05 faded uses) vs 4 reads two days ago (~3.28 faded uses).
        state.merge_report(
            "e",
            &readlog::date_of(now - 30 * D),
            &[(stale_heavy.into(), rep_entry(now - 30 * D, 40, 1000, ""))],
            HL,
        );
        state.merge_report(
            "e",
            &readlog::date_of(now - 2 * D),
            &[(fresh_light.into(), rep_entry(now - 2 * D, 4, 1000, ""))],
            HL,
        );
        let evict = decide(&cfg(), &objs, &state, 1000, now, D, HL, false, &[]);
        assert_eq!(evict.len(), 1);
        assert_eq!(evict[0].0, stale_heavy);
    }

    #[test]
    fn unused_piece_gets_its_crates_expected_uses_and_loses_it_with_age() {
        let now = 100 * D;
        let mut objs = Vec::new();
        let mut state = Summary::default();
        let day_hot = readlog::date_of(now - 3 * D);
        let mut hot_rep = Vec::new();
        for i in 0..10 {
            let k = format!("kache/trusted/artifacts/v3/packs/hot/k{i}.tar.zst");
            objs.push(o(&k, 1000, now - 10 * D));
            hot_rep.push((k, rep_entry(now - 3 * D, 10, 1000, "")));
        }
        state.merge_report("e", &day_hot, &hot_rep, HL);

        let hot_unused = "kache/trusted/artifacts/v3/packs/hot/unused.tar.zst";
        let cold_unused = "kache/trusted/artifacts/v3/packs/cold/unused.tar.zst";
        for i in 0..10 {
            let k = format!("kache/trusted/artifacts/v3/packs/cold/k{i}.tar.zst");
            objs.push(o(&k, 1000, now - 10 * D));
            state.merge_report("e", &day_hot, &[(k, rep_entry(0, 0, 1000, ""))], HL);
        }
        state.merge_report(
            "e",
            &day_hot,
            &[
                (hot_unused.into(), rep_entry(0, 0, 1000, "")),
                (cold_unused.into(), rep_entry(0, 0, 1000, "")),
            ],
            HL,
        );

        // Same age: never-read piece of the hot crate outlives the cold crate's.
        let mut equal_age = objs.clone();
        equal_age.push(o(hot_unused, 1000, now - 3 * D));
        equal_age.push(o(cold_unused, 1000, now - 3 * D));
        let evict = decide(&cfg(), &equal_age, &state, 11_000, now, D, HL, false, &[]);
        let pos = |key: &str| evict.iter().position(|(k, _)| k == key);
        assert!(pos(cold_unused).is_some());
        assert!(pos(hot_unused).is_none());

        // With age: an old never-read piece of the hot crate (30d) loses to a young cold one (2d).
        let mut aged = objs;
        aged.push(o(hot_unused, 1000, now - 30 * D));
        aged.push(o(cold_unused, 1000, now - 2 * D));
        let evict = decide(&cfg(), &aged, &state, 22_000, now, D, HL, false, &[]);
        let p_hot = evict.iter().position(|(k, _)| k == hot_unused).unwrap();
        let p_cold = evict.iter().position(|(k, _)| k == cold_unused).unwrap();
        assert!(p_hot < p_cold);
    }

    #[test]
    fn same_component_two_targets_have_separate_expected_uses() {
        let now = 100 * D;
        let day = readlog::date_of(now - 2 * D);
        let x86 = "x86_64-unknown-linux-gnu";
        let wasm = "wasm32-unknown-unknown";
        let mut objs = Vec::new();
        let mut rep = Vec::new();
        // Same crate `serde`: x86_64 is read often, wasm32 is never read.
        for i in 0..10 {
            let kx = format!("kache/trusted/artifacts/v3/packs/serde/x{i}.tar.zst");
            objs.push(o(&kx, 1000, now - 5 * D));
            rep.push((kx, rep_entry(now - 2 * D, 10, 1000, x86)));

            let kw = format!("kache/trusted/artifacts/v3/packs/serde/w{i}.tar.zst");
            objs.push(o(&kw, 1000, now - 5 * D));
            rep.push((kw, rep_entry(0, 0, 1000, wasm)));
        }
        let x86_unused = "kache/trusted/artifacts/v3/packs/serde/x_unused.tar.zst";
        let wasm_unused = "kache/trusted/artifacts/v3/packs/serde/w_unused.tar.zst";
        let unknown_unused = "kache/trusted/artifacts/v3/packs/serde/u_unused.tar.zst";
        objs.push(o(x86_unused, 1000, now - 2 * D));
        objs.push(o(wasm_unused, 1000, now - 2 * D));
        objs.push(o(unknown_unused, 1000, now - 2 * D));
        rep.push((x86_unused.into(), rep_entry(0, 0, 1000, x86)));
        rep.push((wasm_unused.into(), rep_entry(0, 0, 1000, wasm)));
        rep.push((unknown_unused.into(), rep_entry(0, 0, 1000, "")));

        let mut state = Summary::default();
        state.merge_report("e", &day, &rep, HL);
        // Round-trip through encode/decode to verify target interning persists.
        let state = Summary::decode(&state.encode().unwrap()).unwrap();
        assert_eq!(
            state.target_name(state.get(x86_unused).unwrap().target),
            Some(x86)
        );
        assert_eq!(
            state.target_name(state.get(wasm_unused).unwrap().target),
            Some(wasm)
        );
        assert_eq!(state.get(unknown_unused).unwrap().target, 0);

        let evict = decide(&cfg(), &objs, &state, 25_000, now, D, HL, false, &[]);
        let pos = |key: &str| evict.iter().position(|(k, _)| k == key).unwrap();
        // Cold target goes first, then unknown target (component alone), then hot target.
        assert!(pos(wasm_unused) < pos(unknown_unused));
        assert!(pos(unknown_unused) < pos(x86_unused));
    }

    #[test]
    fn fading_in_two_steps_equals_one_step() {
        let t0 = 1_760_000_000;
        let t1 = t0 + 3 * D + 6 * 3600; // 3.25 days (fractional)
        let t2 = t0 + 11 * D + 18 * 3600; // 11.75 days

        let one_step = fade(25.0, t0, t2, HL);
        let two_step = fade(fade(25.0, t0, t1, HL), t1, t2, HL);
        assert!((one_step - two_step).abs() < 1e-12);

        // Merging two days of reports in order vs out of order produces the same faded uses.
        let day0 = readlog::date_of(t0);
        let day4 = readlog::date_of(t0 + 4 * D);
        let t_now = t0 + 14 * D + 12 * 3600;
        let r0 = vec![("kache/trusted/a".into(), rep_entry(t0, 10, 0, ""))];
        let r4 = vec![("kache/trusted/a".into(), rep_entry(t0 + 4 * D, 6, 0, ""))];

        let mut forward = Summary::default();
        forward.merge_report("e", &day0, &r0, HL);
        forward.merge_report("e", &day4, &r4, HL);

        let mut reverse = Summary::default();
        reverse.merge_report("e", &day4, &r4, HL);
        reverse.merge_report("e", &day0, &r0, HL);

        let d0_ts = parse_day_unix(&day0).unwrap();
        let d4_ts = parse_day_unix(&day4).unwrap();
        let direct = fade(10.0, d0_ts, t_now, HL) + fade(6.0, d4_ts, t_now, HL);
        let fwd_val = forward
            .get("kache/trusted/a")
            .unwrap()
            .uses_at_time(t_now, HL);
        let rev_val = reverse
            .get("kache/trusted/a")
            .unwrap()
            .uses_at_time(t_now, HL);
        assert!((fwd_val - direct).abs() < 1e-12);
        assert!((rev_val - direct).abs() < 1e-12);
    }

    #[test]
    fn reads_old_formats_and_deduplicates_same_day_report() {
        // Old v1 summary (`key\tlast_use`, no header).
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        writeln!(gz, "kache/trusted/a\t1000").unwrap();
        let v1_summary = gz.finish().unwrap();
        let mut summary = Summary::decode(&v1_summary).unwrap();
        let a = summary.get("kache/trusted/a").unwrap();
        assert_eq!(a.last_use, 1000);
        assert_eq!(a.uses, 1.0);
        assert_eq!(a.uses_at, 1000);
        assert!(a.ever_read);
        assert_eq!(a.compile_ms, 0);
        assert_eq!(a.target, 0);

        // Old v1 read report (`key\tlast_use`, no header): decoded with count 1, merged twice -> 1.
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        writeln!(gz, "kache/trusted/b\t2000").unwrap();
        let v1_rep = readlog::decode(&gz.finish().unwrap()).unwrap();
        summary.merge_report("edge-a", "2026-12-30", &v1_rep, HL);
        summary.merge_report("edge-a", "2026-12-30", &v1_rep, HL);
        assert_eq!(summary.get("kache/trusted/b").unwrap().uses, 1.0);

        // v2 read report merged twice counts once, and growing during the same day adds only delta.
        let mut m = HashMap::new();
        m.insert(
            "kache/trusted/artifacts/v3/packs/serde/c.tar.zst".to_string(),
            rep_entry(3000, 4, 2500, "x86_64-unknown-linux-gnu"),
        );
        m.insert(
            "kache/trusted/artifacts/v3/manifests/serde/c.json".to_string(),
            rep_entry(3000, 4, 0, ""),
        );
        let rep1 = readlog::decode(&readlog::encode(&m).unwrap()).unwrap();
        summary.merge_report("edge-a", "2026-12-30", &rep1, HL);
        summary.merge_report("edge-a", "2026-12-30", &rep1, HL);
        let c = summary
            .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
            .unwrap();
        assert_eq!(c.uses, 4.0);
        assert_eq!(c.compile_ms, 2500);
        assert_eq!(
            summary.target_name(c.target),
            Some("x86_64-unknown-linux-gnu")
        );

        // Same day's report grows from 4 to 7 reads: only +3 added.
        for e in m.values_mut() {
            e.reads = 7;
            e.last_use = 3500;
        }
        let rep2 = readlog::decode(&readlog::encode(&m).unwrap()).unwrap();
        summary.merge_report("edge-a", "2026-12-30", &rep2, HL);
        assert_eq!(
            summary
                .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
                .unwrap()
                .uses,
            7.0
        );

        // Another edge on the same day adds independently.
        summary.merge_report("edge-b", "2026-12-30", &rep1, HL);
        assert_eq!(
            summary
                .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
                .unwrap()
                .uses,
            11.0
        );

        // Next day adds faded reads; re-merging yesterday's report must not change the faded count.
        let rep_next = vec![(
            "kache/trusted/artifacts/v3/packs/serde/c.tar.zst".to_string(),
            rep_entry(90_000, 2, 2500, "x86_64-unknown-linux-gnu"),
        )];
        summary.merge_report("edge-a", "2026-12-31", &rep_next, HL);
        let after_next = summary
            .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
            .unwrap()
            .uses;
        let expected_after_next = 11.0 * 0.5_f64.powf(1.0 / HL) + 2.0;
        assert!((after_next - expected_after_next).abs() < 1e-12);

        summary.merge_report("edge-a", "2026-12-30", &rep2, HL);
        summary.merge_report("edge-a", "2026-12-31", &rep_next, HL);
        assert_eq!(
            summary
                .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
                .unwrap()
                .uses,
            after_next
        );

        // Summary v2 round-trip preserves piece state, targets, and dedup state.
        let mut back = Summary::decode(&summary.encode().unwrap()).unwrap();
        let bc = back
            .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
            .unwrap();
        assert!((bc.uses - after_next).abs() < 1e-12);
        assert_eq!(bc.compile_ms, 2500);
        assert_eq!(
            back.target_name(bc.target),
            Some("x86_64-unknown-linux-gnu")
        );
        // Merging the same day's report again after reload still counts once.
        back.merge_report("edge-a", "2026-12-31", &rep_next, HL);
        assert!(
            (back
                .get("kache/trusted/artifacts/v3/packs/serde/c.tar.zst")
                .unwrap()
                .uses
                - after_next)
                .abs()
                < 1e-12
        );
    }

    #[test]
    fn finish_sweep_prunes_gone_pieces_and_compacts_ids_and_targets() {
        let now = parse_day_unix("2026-12-31").unwrap() + 3600;
        let p_gone = "kache/trusted/artifacts/v3/packs/serde/gone.tar.zst";
        let p_kept = "kache/trusted/artifacts/v3/packs/serde/kept.tar.zst";
        let listing = vec![o(p_gone, 1000, now - 10 * D), o(p_kept, 1000, now - 10 * D)];
        let rep = vec![
            (
                p_gone.into(),
                rep_entry(now - 3600, 3, 500, "wasm32-unknown-unknown"),
            ),
            (
                p_kept.into(),
                rep_entry(now - 3600, 5, 800, "x86_64-unknown-linux-gnu"),
            ),
        ];
        let mut summary = Summary::default();
        summary.merge_report("edge-a", "2026-12-31", &rep, HL);
        summary.finish_sweep(
            &listing,
            &[(p_gone.to_string(), 1000)],
            now,
            &HashSet::new(),
        );
        assert!(summary.get(p_gone).is_none());
        let kept = summary.get(p_kept).unwrap();
        assert_eq!(kept.uses, 5.0);
        assert_eq!(
            summary.target_name(kept.target),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(summary.targets.len(), 1);
        // Re-merging the same day's report after ID compaction still counts once.
        summary.merge_report(
            "edge-a",
            "2026-12-31",
            &[(
                p_kept.into(),
                rep_entry(now - 3600, 5, 800, "x86_64-unknown-linux-gnu"),
            )],
            HL,
        );
        assert_eq!(summary.get(p_kept).unwrap().uses, 5.0);
    }

    #[test]
    fn unknown_compile_time_uses_class_median_per_byte() {
        let now = 100 * D;
        let day = readlog::date_of(now - 10 * D);
        // BuildTrusted known rates: 0.1, 1.0, 10.0 ms/B -> median = 1.0 ms/B.
        // BuildCi known rates: 10.0, 20.0, 30.0 ms/B -> median = 20.0 ms/B (worth factor 0.5 -> 10.0).
        let objs = vec![
            o("kache/trusted/k1", 100, now - 10 * D),
            o("kache/trusted/k2", 100, now - 10 * D),
            o("kache/trusted/k3", 100, now - 10 * D),
            o("kache/trusted/unk", 100, now - 10 * D), // unknown -> 1.0 ms/B -> worth 1.0
            o("kache/trusted/ref", 100, now - 10 * D), // known 0.5 ms/B -> worth 0.5 (loses to unk)
            o("kache/ci/c1", 100, now - 10 * D),
            o("kache/ci/c2", 100, now - 10 * D),
            o("kache/ci/c3", 100, now - 10 * D),
            o("kache/ci/unk", 100, now - 10 * D), // unknown -> 20.0 ms/B * 0.5 -> worth 10.0 (beats trusted/unk)
        ];
        let mut rep = Vec::new();
        for (k, ms) in [
            ("kache/trusted/k1", 10),
            ("kache/trusted/k2", 100),
            ("kache/trusted/k3", 1000),
            ("kache/trusted/ref", 50),
            ("kache/ci/c1", 1000),
            ("kache/ci/c2", 2000),
            ("kache/ci/c3", 3000),
            ("kache/trusted/unk", 0),
            ("kache/ci/unk", 0),
        ] {
            rep.push((k.into(), rep_entry(now - 10 * D, 1, ms, "")));
        }
        let mut state = Summary::default();
        state.merge_report("e", &day, &rep, HL);
        let evict = decide(&cfg(), &objs, &state, 10_000, now, D, HL, false, &[]);
        let pos = |key: &str| evict.iter().position(|(k, _)| k == key).unwrap();
        // ref (0.5) < trusted/unk (1.0, class median) < ci/unk (10.0, ci class median * 0.5)
        assert!(pos("kache/trusted/ref") < pos("kache/trusted/unk"));
        assert!(pos("kache/trusted/unk") < pos("kache/ci/unk"));
    }

    #[test]
    fn decide_handles_200k_objects_with_100k_removals_fast() {
        let now = 100 * D;
        let cfg = cfg();
        let mut objs = Vec::with_capacity(200_000);
        let mut rep = Vec::with_capacity(25_000);
        // 100,000 kache groups (100,000 manifests + 100,000 packs = 200,000 objects).
        for i in 0..100_000u64 {
            let crate_idx = i % 100;
            let m = format!("kache/trusted/artifacts/v3/manifests/c{crate_idx}/k{i}.json");
            let p = format!("kache/trusted/artifacts/v3/packs/c{crate_idx}/k{i}.tar.zst");
            objs.push(o(&m, 500, now - 10 * D));
            objs.push(o(&p, 9500, now - 10 * D));
            if i % 4 == 0 {
                let target = if i % 8 == 0 {
                    "x86_64-unknown-linux-gnu"
                } else {
                    "aarch64-unknown-linux-gnu"
                };
                rep.push((
                    p,
                    rep_entry(now - 5 * D, (i % 7) + 1, 1000 + (i % 5000), target),
                ));
            }
        }
        let mut state = Summary::default();
        state.merge_report("e", &readlog::date_of(now - 5 * D), &rep, HL);
        // Need half the bytes -> 50,000 groups = 100,000 object removals.
        let need = 50_000 * 10_000;
        let start = std::time::Instant::now();
        let evict = decide(&cfg, &objs, &state, need, now, D, HL, false, &[]);
        let elapsed = start.elapsed();
        assert_eq!(evict.len(), 100_000);
        assert!(
            elapsed.as_secs() < 10,
            "decide took too long on 200k objects: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn delete_evicted_sends_manifests_before_packs_and_skips_pack_of_refused_manifest() {
        use bytes::Bytes;
        use http_body_util::{BodyExt, Full};
        use hyper::server::conn::http1;
        use hyper::service::service_fn;
        use hyper::{Request, Response, StatusCode};
        use hyper_util::rt::TokioIo;
        use std::sync::{Arc, Mutex};

        let batches: Arc<Mutex<Vec<Vec<String>>>> = Default::default();
        let batches_c = batches.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let batches_c = batches_c.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let batches_c = batches_c.clone();
                        async move {
                            let body = req.into_body().collect().await.unwrap().to_bytes().to_vec();
                            let xml = String::from_utf8(body).unwrap();
                            let keys: Vec<String> = crate::xml::records(&xml, "Object")
                                .unwrap()
                                .into_iter()
                                .filter_map(|r| r.get("Key").cloned())
                                .collect();
                            batches_c.lock().unwrap().push(keys);
                            let resp = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeleteResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Error><Key>kache/trusted/artifacts/v3/manifests/serde/k2.json</Key><Code>AccessDenied</Code><Message>no</Message></Error>
</DeleteResult>"#;
                            let mut r = Response::new(Full::new(Bytes::from(resp)));
                            *r.status_mut() = StatusCode::OK;
                            Ok::<_, std::convert::Infallible>(r)
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });

        let kp = crate::creds::KeyPair {
            access_key: "ak".into(),
            secret_key: "sk".into(),
        };
        let backend = Backend::new(&format!("http://{addr}"), "r", "cache", kp).unwrap();
        let m1 = "kache/trusted/artifacts/v3/manifests/serde/k1.json".to_string();
        let p1 = "kache/trusted/artifacts/v3/packs/serde/k1.tar.zst".to_string();
        let m2 = "kache/trusted/artifacts/v3/manifests/serde/k2.json".to_string();
        let p2 = "kache/trusted/artifacts/v3/packs/serde/k2.tar.zst".to_string();
        let order = vec![
            (m1.clone(), 10),
            (p1.clone(), 100),
            (m2.clone(), 10),
            (p2.clone(), 100),
        ];
        let deleted = delete_evicted(&backend, &order, false).await.unwrap();
        let log = batches.lock().unwrap();
        assert_eq!(log.len(), 2);
        // Batch 1: manifests only.
        assert_eq!(log[0], vec![m1.clone(), m2]);
        // Batch 2: packs only, excluding k2 whose manifest failed.
        assert_eq!(log[1], vec![p1.clone()]);
        assert_eq!(deleted, vec![(m1, 10), (p1, 100)]);
    }
}
