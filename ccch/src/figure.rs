//! The daily figure: how much compile time each edge saved, and how much was lost because a piece the sweeper had removed was asked
//! for again. It tells whether the rule for what stays in the store is the right one.
//!
//! - Saved: every read of a pack x its compile time, from the edge's own read report. What kache finds in the store on the job's own
//!   disk never reaches an edge and is not in here.
//! - Lost: the compile time of every piece an edge was asked for after its removal, once per edge and day, since the first job that
//!   misses it compiles it and puts it back.
//!
//! The sweeper works it out, because it alone knows what was removed. The edges only write down what they did not have.

use crate::backend::{Backend, ListEntry};
use crate::metrics::Metrics;
use crate::readlog::{self, Entry};
use crate::sweep::{SWEEPS_PREFIX, group_of, is_manifest_key};
use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

pub const FIGURES_PREFIX: &str = "_ccch/figures/";
/// A removal counts against the rule for this long; older lists are not read.
const REMOVED_DAYS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Figure {
    /// Reads that spared a compile run of known length, and their sum.
    pub reads: u64,
    pub saved_ms: u64,
    /// Reads of pieces whose compile time nobody knows (sccache has none).
    pub reads_unknown: u64,
    /// Pieces asked for after their removal, and the compile time of those where it is known.
    pub lost: u64,
    pub lost_ms: u64,
    pub lost_unknown: u64,
}

/// One removed piece: when it went (Unix seconds) and what it had cost to compile (0: unknown).
type Removed = HashMap<String, (i64, u64)>;

/// A hit of kache reads a manifest and a pack; the pack is the hit.
pub fn saved(report: &[(String, Entry)]) -> Figure {
    let mut f = Figure::default();
    for (key, e) in report {
        if e.reads == 0 || is_manifest_key(key) {
            continue;
        }
        if e.compile_ms > 0 {
            f.reads += e.reads;
            f.saved_ms += e.reads * e.compile_ms;
        } else {
            f.reads_unknown += e.reads;
        }
    }
    f
}

/// Adds what one edge's misses of a day say about the removals before them.
pub fn add_lost(f: &mut Figure, misses: &[(String, Entry)], removed: &Removed) {
    let mut seen = HashSet::new();
    for (key, e) in misses {
        let group = group_of(key);
        let Some((gone, ms)) = removed.get(&group) else {
            continue; // never stored, so nothing the rule could have kept
        };
        if e.last_use < *gone || !seen.insert(group) {
            continue;
        }
        if *ms > 0 {
            f.lost += 1;
            f.lost_ms += ms;
        } else {
            f.lost_unknown += 1;
        }
    }
}

/// Reads one list of removed keys (`key<TAB>size[<TAB>compile_ms]`) and keeps the groups somebody missed.
pub fn read_removed(
    data: &[u8],
    gone: i64,
    wanted: &HashSet<String>,
    into: &mut Removed,
) -> Result<()> {
    let mut text = String::new();
    GzDecoder::new(data).read_to_string(&mut text)?;
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(key), Some(_size)) = (parts.next(), parts.next()) else {
            continue;
        };
        let group = group_of(key);
        if !wanted.contains(&group) {
            continue;
        }
        let ms = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let r = into.entry(group).or_insert((gone, 0));
        // removed twice within the month: the later removal is the one a miss can follow
        if gone > r.0 {
            *r = (gone, ms);
        } else if gone == r.0 {
            r.1 = r.1.max(ms); // the manifest's line has no compile time, the pack's has
        }
    }
    Ok(())
}

/// `_ccch/sweeps/2026-12-31-1767157200.tsv.gz` -> the second of the sweep.
fn swept_at(key: &str) -> Option<i64> {
    let name = key.strip_prefix(SWEEPS_PREFIX)?.strip_suffix(".tsv.gz")?;
    name.rsplit_once('-')?.1.parse().ok()
}

/// `<prefix><edge>/<day>.tsv.gz` -> the edge, if it is that day's.
fn edge_of<'a>(key: &'a str, prefix: &str, day: &str) -> Option<&'a str> {
    let (edge, file) = key.strip_prefix(prefix)?.split_once('/')?;
    (file.strip_suffix(".tsv.gz")? == day).then_some(edge)
}

/// Works out yesterday's figure, leaves it in the store and in the metrics. It only reads what the edges and earlier sweeps wrote.
pub async fn run(
    backend: &Backend,
    listing: &[ListEntry],
    now: i64,
    metrics: &Metrics,
    dry_run: bool,
) -> Result<BTreeMap<String, Figure>> {
    let day = readlog::date_of(now - 86400);
    let mut figures: BTreeMap<String, Figure> = BTreeMap::new();
    let mut misses: Vec<(String, Vec<(String, Entry)>)> = Vec::new();
    for o in listing {
        if let Some(edge) = edge_of(&o.key, readlog::STORE_PREFIX, &day) {
            let data = backend.get_bytes(&o.key).await?.unwrap_or_default();
            figures.insert(
                edge.into(),
                saved(&readlog::decode(&data).with_context(|| o.key.clone())?),
            );
        } else if let Some(edge) = edge_of(&o.key, readlog::MISSES_PREFIX, &day) {
            let data = backend.get_bytes(&o.key).await?.unwrap_or_default();
            misses.push((
                edge.into(),
                readlog::decode(&data).with_context(|| o.key.clone())?,
            ));
        }
    }
    let wanted: HashSet<String> = misses
        .iter()
        .flat_map(|(_, m)| m.iter().map(|(k, _)| group_of(k)))
        .collect();
    let mut removed = Removed::new();
    if !wanted.is_empty() {
        for o in listing {
            if let Some(gone) = swept_at(&o.key)
                && gone + REMOVED_DAYS * 86400 >= now
                && let Some(data) = backend.get_bytes(&o.key).await?
            {
                read_removed(&data, gone, &wanted, &mut removed).with_context(|| o.key.clone())?;
            }
        }
    }
    for (edge, m) in &misses {
        add_lost(figures.entry(edge.clone()).or_default(), m, &removed);
    }
    for (edge, f) in &figures {
        tracing::info!(
            edge,
            day,
            saved_s = f.saved_ms / 1000,
            lost_s = f.lost_ms / 1000,
            reads = f.reads,
            reads_unknown = f.reads_unknown,
            lost = f.lost,
            lost_unknown = f.lost_unknown,
            "compile time saved and lost"
        );
        let set = |name: &str, v: u64| metrics.set(&format!("{name}{{edge=\"{edge}\"}}"), v as f64);
        set("ccch_day_saved_seconds", f.saved_ms / 1000);
        set("ccch_day_lost_seconds", f.lost_ms / 1000);
        set("ccch_day_reads_unknown", f.reads_unknown);
        set("ccch_day_lost_unknown", f.lost_unknown);
    }
    if !dry_run && !figures.is_empty() {
        let mut text =
            String::from("edge\treads\tsaved_ms\treads_unknown\tlost\tlost_ms\tlost_unknown\n");
        for (edge, f) in &figures {
            text.push_str(&format!(
                "{edge}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                f.reads, f.saved_ms, f.reads_unknown, f.lost, f.lost_ms, f.lost_unknown
            ));
        }
        let key = format!("{FIGURES_PREFIX}{day}.tsv");
        backend
            .put_bytes(&key, text.into_bytes(), Some("text/tab-separated-values"))
            .await?;
    }
    Ok(figures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    const M: &str = "kache/trusted/artifacts/v3/manifests/serde/aa.json";
    const P: &str = "kache/trusted/artifacts/v3/packs/serde/aa.tar.zst";

    fn e(last_use: i64, reads: u64, compile_ms: u64) -> Entry {
        Entry {
            last_use,
            reads,
            compile_ms,
            ..Entry::default()
        }
    }

    fn list(lines: &str) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(lines.as_bytes()).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn a_hit_counts_once_with_its_compile_time() {
        let f = saved(&[
            (M.into(), e(10, 3, 0)),
            (P.into(), e(10, 3, 2000)),
            ("sccache/trusted/a/b/c".into(), e(10, 5, 0)),
            // written today, read by nobody
            (P.replace("aa", "bb"), e(0, 0, 9000)),
        ]);
        assert_eq!((f.reads, f.saved_ms, f.reads_unknown), (3, 6000, 5));
    }

    #[test]
    fn only_a_miss_after_the_removal_is_a_loss_and_only_once() {
        let wanted: HashSet<String> = [group_of(M)].into();
        let mut removed = Removed::new();
        read_removed(
            &list(&format!("{M}\t10\t0\n{P}\t100\t7000\nother/key\t5\n")),
            500,
            &wanted,
            &mut removed,
        )
        .unwrap();
        assert_eq!(removed, HashMap::from([(group_of(P), (500, 7000))]));

        let mut f = Figure::default();
        add_lost(&mut f, &[(M.into(), e(499, 1, 0))], &removed);
        assert_eq!(f, Figure::default());
        // the manifest and the pack of one piece, asked for several times
        add_lost(
            &mut f,
            &[(M.into(), e(600, 4, 0)), (P.into(), e(601, 1, 0))],
            &removed,
        );
        assert_eq!((f.lost, f.lost_ms, f.lost_unknown), (1, 7000, 0));
        // never stored
        add_lost(&mut f, &[(M.replace("aa", "cc"), e(600, 1, 0))], &removed);
        assert_eq!(f.lost, 1);
    }

    #[test]
    fn lists_from_before_this_version_have_no_compile_time() {
        let wanted: HashSet<String> = [group_of(M)].into();
        let mut removed = Removed::new();
        read_removed(
            &list(&format!("{M}\t10\n{P}\t100\n")),
            500,
            &wanted,
            &mut removed,
        )
        .unwrap();
        let mut f = Figure::default();
        add_lost(&mut f, &[(M.into(), e(600, 1, 0))], &removed);
        assert_eq!((f.lost, f.lost_unknown), (0, 1));
        // removed again later, this time with its compile time
        read_removed(
            &list(&format!("{P}\t100\t7000\n")),
            700,
            &wanted,
            &mut removed,
        )
        .unwrap();
        assert_eq!(removed[&group_of(P)], (700, 7000));
    }

    #[test]
    fn names_in_the_store() {
        assert_eq!(
            swept_at("_ccch/sweeps/2026-12-31-1767157200.tsv.gz"),
            Some(1767157200)
        );
        assert_eq!(swept_at("_ccch/sweeps/readme"), None);
        let key = "_ccch/reads/fra-b/2026-12-30.tsv.gz";
        assert_eq!(edge_of(key, "_ccch/reads/", "2026-12-30"), Some("fra-b"));
        assert_eq!(edge_of(key, "_ccch/reads/", "2026-12-31"), None);
    }

    /// Yesterday's reports of two edges, their misses and an old sweep, all in a store that keeps what is put into it.
    #[tokio::test]
    async fn yesterday_from_the_store() {
        use bytes::Bytes;
        use http_body_util::{BodyExt, Full};
        use hyper::{Method, Request, Response, server::conn::http1, service::service_fn};
        use std::sync::{Arc, Mutex};

        let now = 1_767_157_200; // 2025-12-31 05:00 UTC
        let day = readlog::date_of(now - 86400);
        let report =
            |key: &str, e: Entry| readlog::encode(&HashMap::from([(key.to_string(), e)])).unwrap();
        let gone = now - 3 * 86400;
        let files = HashMap::from([
            (
                format!("_ccch/reads/srv/{day}.tsv.gz"),
                report(P, e(now - 86400, 4, 1500)),
            ),
            // today's is not finished and does not count
            (
                "_ccch/reads/srv/2025-12-31.tsv.gz".into(),
                report(P, e(now, 9, 1500)),
            ),
            (
                format!("_ccch/misses/fra-b/{day}.tsv.gz"),
                report(M, e(now - 86400, 2, 0)),
            ),
            (
                format!("_ccch/sweeps/2025-12-28-{gone}.tsv.gz"),
                list(&format!("{M}\t10\t0\n{P}\t100\t7000\n")),
            ),
        ]);
        let listing: Vec<ListEntry> = files
            .iter()
            .map(|(k, v)| ListEntry {
                key: k.clone(),
                size: v.len() as u64,
                last_modified: now,
            })
            .collect();
        let files = Arc::new(Mutex::new(files));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let held = files.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let held = held.clone();
                let answer = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let held = held.clone();
                    async move {
                        let key = req.uri().path().trim_start_matches("/cache/").to_string();
                        let put = req.method() == Method::PUT;
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let mut held = held.lock().unwrap();
                        let (status, body) = if put {
                            held.insert(key, body.to_vec());
                            (200, Bytes::new())
                        } else {
                            match held.get(&key) {
                                Some(v) => (200, Bytes::from(v.clone())),
                                None => (404, Bytes::new()),
                            }
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(status)
                                .body(Full::new(body))
                                .unwrap(),
                        )
                    }
                });
                tokio::spawn(async move {
                    let io = hyper_util::rt::TokioIo::new(stream);
                    let _ = http1::Builder::new().serve_connection(io, answer).await;
                });
            }
        });
        let kp = crate::creds::KeyPair {
            access_key: "ak".into(),
            secret_key: "sk".into(),
        };
        let backend = Backend::new(&format!("http://{addr}"), "r", "cache", kp).unwrap();
        let metrics = Metrics::new(None);
        let f = run(&backend, &listing, now, &metrics, false).await.unwrap();
        assert_eq!(
            (f["srv"].reads, f["srv"].saved_ms, f["srv"].lost),
            (4, 6000, 0)
        );
        assert_eq!((f["fra-b"].lost, f["fra-b"].lost_ms), (1, 7000));
        let kept = files.lock().unwrap()[&format!("_ccch/figures/{day}.tsv")].clone();
        assert!(
            String::from_utf8(kept)
                .unwrap()
                .contains("srv\t4\t6000\t0\t0\t0\t0\n")
        );
        let shown = metrics.render();
        assert!(
            shown.contains("ccch_day_saved_seconds{edge=\"srv\"} 6"),
            "{shown}"
        );
        assert!(
            shown.contains("ccch_day_lost_seconds{edge=\"fra-b\"} 7"),
            "{shown}"
        );
    }
}
