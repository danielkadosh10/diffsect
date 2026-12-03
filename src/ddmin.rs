use crate::runner::{ProbeResult, Verdict};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Instant;

#[derive(Debug, Clone)]
pub enum BisectError {
    EmptyDiff,
    BaseAlreadyFails {
        verdict: Verdict,
        output_tail: String,
    },
    FullDiffPasses,
    FullDiffUnresolved {
        reason: String,
        output_tail: String,
    },
}

impl fmt::Display for BisectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BisectError::EmptyDiff => write!(f, "no hunks found in diff"),
            BisectError::BaseAlreadyFails { verdict, .. } => {
                write!(f, "base revision already fails ({:?}); cannot bisect", verdict)
            }
            BisectError::FullDiffPasses => {
                write!(f, "full diff passed the test command; nothing to bisect")
            }
            BisectError::FullDiffUnresolved { reason, .. } => {
                write!(
                    f,
                    "full diff returned UNRESOLVED ({}); adjust --fail-match or --no-heuristics",
                    reason
                )
            }
        }
    }
}

impl std::error::Error for BisectError {}

#[derive(Debug, Clone)]
pub struct BisectOptions {
    pub jobs: usize,
    pub find_all: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BisectReport {
    pub total_hunks: usize,
    pub culprit_hunk_ids: Vec<usize>,
    pub additional_culprit_sets: Vec<Vec<usize>>,
    pub clean_rest_verdict: Verdict,
    pub probes_run: usize,
    pub cache_hits: usize,
    pub unresolved_probes: usize,
    pub elapsed_ms: u64,
    pub base_duration_ms: u64,
    pub full_duration_ms: u64,
    pub full_failure_tail: String,
}

#[derive(Debug, Clone)]
pub struct ProgressEvent {
    pub probe_num: usize,
    pub subset_len: usize,
    pub total_hunks: usize,
    pub current_best_len: usize,
    pub verdict: Verdict,
    pub duration_ms: u64,
}

/// Run parallel 3-state delta debugging (`ddmin`) over `0..total_hunks`.
///
/// `probe` evaluates any sorted subset of hunk IDs and returns a `ProbeResult`.
/// `on_progress` is invoked after each uncached probe completes.
pub fn bisect<F, P>(
    total_hunks: usize,
    opts: &BisectOptions,
    probe: &F,
    on_progress: &P,
) -> Result<BisectReport, BisectError>
where
    F: Fn(&[usize]) -> ProbeResult + Sync,
    P: Fn(ProgressEvent) + Sync,
{
    if total_hunks == 0 {
        return Err(BisectError::EmptyDiff);
    }

    let start = Instant::now();
    let jobs = opts.jobs.max(1);
    let all_hunks: Vec<usize> = (0..total_hunks).collect();

    // Pre-flight: run base (empty) and full diff in parallel!
    let (base_res, full_res) = thread::scope(|s| {
        let base_h = s.spawn(|| probe(&[]));
        let full_h = s.spawn(|| probe(&all_hunks));
        (base_h.join().unwrap(), full_h.join().unwrap())
    });

    if !base_res.verdict.is_pass() {
        return Err(BisectError::BaseAlreadyFails {
            verdict: base_res.verdict,
            output_tail: base_res.output_tail,
        });
    }

    match &full_res.verdict {
        Verdict::Pass => return Err(BisectError::FullDiffPasses),
        Verdict::Unresolved(reason) => {
            return Err(BisectError::FullDiffUnresolved {
                reason: reason.clone(),
                output_tail: full_res.output_tail,
            });
        }
        Verdict::Fail => {}
    }

    let state = SharedState {
        cache: Mutex::new(HashMap::new()),
        probes_run: AtomicUsize::new(2), // base + full
        cache_hits: AtomicUsize::new(0),
        unresolved_probes: AtomicUsize::new(0),
        total_hunks,
    };

    {
        let mut cache = state.cache.lock().unwrap();
        cache.insert(vec![], Verdict::Pass);
        cache.insert(all_hunks.clone(), Verdict::Fail);
    }

    let culprit_hunk_ids = ddmin_minimize(all_hunks.clone(), jobs, &state, probe, on_progress);

    // Post-bisect Clean Rest check: evaluate H \ C
    let mut remaining: Vec<usize> = all_hunks
        .iter()
        .copied()
        .filter(|id| !culprit_hunk_ids.contains(id))
        .collect();

    let clean_rest_verdict = evaluate_cached(&remaining, culprit_hunk_ids.len(), &state, probe, on_progress);

    let mut additional_culprit_sets = Vec::new();
    if opts.find_all && clean_rest_verdict.is_fail() {
        let mut rest_verdict = clean_rest_verdict.clone();
        while rest_verdict.is_fail() && !remaining.is_empty() {
            let next_culprit = ddmin_minimize(remaining.clone(), jobs, &state, probe, on_progress);
            remaining.retain(|id| !next_culprit.contains(id));
            additional_culprit_sets.push(next_culprit);
            if remaining.is_empty() {
                break;
            }
            rest_verdict = evaluate_cached(&remaining, remaining.len(), &state, probe, on_progress);
        }
    }

    Ok(BisectReport {
        total_hunks,
        culprit_hunk_ids,
        additional_culprit_sets,
        clean_rest_verdict,
        probes_run: state.probes_run.load(Ordering::Relaxed),
        cache_hits: state.cache_hits.load(Ordering::Relaxed),
        unresolved_probes: state.unresolved_probes.load(Ordering::Relaxed),
        elapsed_ms: start.elapsed().as_millis() as u64,
        base_duration_ms: base_res.duration_ms,
        full_duration_ms: full_res.duration_ms,
        full_failure_tail: full_res.output_tail,
    })
}

struct SharedState {
    cache: Mutex<HashMap<Vec<usize>, Verdict>>,
    probes_run: AtomicUsize,
    cache_hits: AtomicUsize,
    unresolved_probes: AtomicUsize,
    total_hunks: usize,
}

fn evaluate_cached<F, P>(
    subset: &[usize],
    current_best_len: usize,
    state: &SharedState,
    probe: &F,
    on_progress: &P,
) -> Verdict
where
    F: Fn(&[usize]) -> ProbeResult + Sync,
    P: Fn(ProgressEvent) + Sync,
{
    let key = subset.to_vec();
    {
        let cache = state.cache.lock().unwrap();
        if let Some(v) = cache.get(&key) {
            state.cache_hits.fetch_add(1, Ordering::Relaxed);
            return v.clone();
        }
    }

    let res = probe(subset);
    let probe_num = state.probes_run.fetch_add(1, Ordering::Relaxed) + 1;
    if res.verdict.is_unresolved() {
        state.unresolved_probes.fetch_add(1, Ordering::Relaxed);
    }

    {
        let mut cache = state.cache.lock().unwrap();
        cache.insert(key, res.verdict.clone());
    }

    on_progress(ProgressEvent {
        probe_num,
        subset_len: subset.len(),
        total_hunks: state.total_hunks,
        current_best_len,
        verdict: res.verdict.clone(),
        duration_ms: res.duration_ms,
    });

    res.verdict
}

/// Evaluate candidate subsets in parallel batches of `jobs`, stopping early as soon as
/// any batch finds a `Fail` verdict. Returns the smallest failing candidate found.
fn find_first_failing_parallel<F, P>(
    candidates: Vec<Vec<usize>>,
    jobs: usize,
    current_best_len: usize,
    state: &SharedState,
    probe: &F,
    on_progress: &P,
) -> Option<Vec<usize>>
where
    F: Fn(&[usize]) -> ProbeResult + Sync,
    P: Fn(ProgressEvent) + Sync,
{
    if candidates.is_empty() {
        return None;
    }

    // Check cache synchronously first — free wins!
    let mut uncached = Vec::new();
    let mut cached_winner: Option<Vec<usize>> = None;
    {
        let cache = state.cache.lock().unwrap();
        for cand in candidates {
            if let Some(v) = cache.get(&cand) {
                state.cache_hits.fetch_add(1, Ordering::Relaxed);
                if v.is_fail() {
                    let is_smaller = cached_winner
                        .as_ref()
                        .map(|w| cand.len() < w.len())
                        .unwrap_or(true);
                    if is_smaller {
                        cached_winner = Some(cand);
                    }
                }
            } else {
                uncached.push(cand);
            }
        }
    }

    if cached_winner.is_some() {
        return cached_winner;
    }

    // Deduplicate uncached candidates while preserving order
    let mut deduped: Vec<Vec<usize>> = Vec::with_capacity(uncached.len());
    for cand in uncached {
        if !deduped.contains(&cand) {
            deduped.push(cand);
        }
    }

    for batch in deduped.chunks(jobs) {
        let found_fail = AtomicBool::new(false);
        let results: Vec<(Vec<usize>, Verdict)> = thread::scope(|s| {
            let handles: Vec<_> = batch
                .iter()
                .map(|cand| {
                    let found_ref = &found_fail;
                    s.spawn(move || {
                        if found_ref.load(Ordering::Relaxed) {
                            return None;
                        }
                        let v = evaluate_cached(cand, current_best_len, state, probe, on_progress);
                        if v.is_fail() {
                            found_ref.store(true, Ordering::Relaxed);
                        }
                        Some((cand.clone(), v))
                    })
                })
                .collect();

            handles
                .into_iter()
                .filter_map(|h| h.join().unwrap())
                .collect()
        });

        let best = results
            .into_iter()
            .filter(|(_, v)| v.is_fail())
            .map(|(c, _)| c)
            .min_by_key(|c| c.len());

        if best.is_some() {
            return best;
        }
    }

    None
}

fn ddmin_minimize<F, P>(
    mut current: Vec<usize>,
    jobs: usize,
    state: &SharedState,
    probe: &F,
    on_progress: &P,
) -> Vec<usize>
where
    F: Fn(&[usize]) -> ProbeResult + Sync,
    P: Fn(ProgressEvent) + Sync,
{
    if current.len() <= 1 {
        return current;
    }

    let mut n: usize = 2;

    loop {
        if current.len() <= 1 {
            break;
        }
        let chunks = split_into_n(&current, n);

        // Phase 1: Reduce to subset (delta_i)
        if let Some(smaller) =
            find_first_failing_parallel(chunks.clone(), jobs, current.len(), state, probe, on_progress)
        {
            current = smaller;
            n = 2;
            continue;
        }

        // Phase 2: Reduce to complement (nabla_i = current \ delta_i)
        let complements: Vec<Vec<usize>> = chunks
            .iter()
            .map(|chunk| {
                current
                    .iter()
                    .copied()
                    .filter(|id| !chunk.contains(id))
                    .collect::<Vec<_>>()
            })
            .filter(|comp| !comp.is_empty())
            .collect();

        if let Some(smaller) =
            find_first_failing_parallel(complements, jobs, current.len(), state, probe, on_progress)
        {
            current = smaller;
            n = (n - 1).max(2).min(current.len());
            continue;
        }

        // Phase 3: Increase granularity
        if n < current.len() {
            n = (n * 2).min(current.len());
        } else {
            break;
        }
    }

    current
}

fn split_into_n(items: &[usize], n: usize) -> Vec<Vec<usize>> {
    let n = n.min(items.len()).max(1);
    let base = items.len() / n;
    let rem = items.len() % n;
    let mut chunks = Vec::with_capacity(n);
    let mut start = 0;
    for i in 0..n {
        let len = base + if i < rem { 1 } else { 0 };
        chunks.push(items[start..start + len].to_vec());
        start += len;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> ProbeResult {
        ProbeResult {
            verdict: Verdict::Pass,
            exit_code: Some(0),
            duration_ms: 1,
            output_tail: String::new(),
        }
    }

    fn fail() -> ProbeResult {
        ProbeResult {
            verdict: Verdict::Fail,
            exit_code: Some(1),
            duration_ms: 1,
            output_tail: "AssertionError".to_string(),
        }
    }

    fn unresolved() -> ProbeResult {
        ProbeResult {
            verdict: Verdict::Unresolved("SyntaxError".to_string()),
            exit_code: Some(2),
            duration_ms: 1,
            output_tail: "SyntaxError".to_string(),
        }
    }

    #[test]
    fn isolates_single_culprit_in_log_probes() {
        let opts = BisectOptions {
            jobs: 4,
            find_all: false,
        };
        let report = bisect(
            20,
            &opts,
            &|subset| {
                if subset.contains(&13) {
                    fail()
                } else {
                    ok()
                }
            },
            &|_| {},
        )
        .unwrap();

        assert_eq!(report.culprit_hunk_ids, vec![13]);
        assert!(report.clean_rest_verdict.is_pass());
        assert!(
            report.probes_run <= 16,
            "expected logarithmic probes, got {}",
            report.probes_run
        );
    }

    #[test]
    fn handles_coupled_pair_with_unresolved_intermediate() {
        // Hunk 9 depends on Hunk 2 (without 2, including 9 causes SyntaxError = Unresolved).
        // Together {2, 9} trigger the real test failure.
        let opts = BisectOptions {
            jobs: 4,
            find_all: false,
        };
        let report = bisect(
            12,
            &opts,
            &|subset| {
                let has_2 = subset.contains(&2);
                let has_9 = subset.contains(&9);
                if has_2 && has_9 {
                    fail()
                } else if has_9 && !has_2 {
                    unresolved()
                } else {
                    ok()
                }
            },
            &|_| {},
        )
        .unwrap();

        assert_eq!(report.culprit_hunk_ids, vec![2, 9]);
        assert!(report.clean_rest_verdict.is_pass());
        assert!(report.unresolved_probes > 0);
    }

    #[test]
    fn finds_multiple_independent_culprits_with_find_all() {
        let opts = BisectOptions {
            jobs: 4,
            find_all: true,
        };
        let report = bisect(
            10,
            &opts,
            &|subset| {
                if subset.contains(&3) || subset.contains(&7) {
                    fail()
                } else {
                    ok()
                }
            },
            &|_| {},
        )
        .unwrap();

        let mut all_found: Vec<usize> = report.culprit_hunk_ids.clone();
        for extra in &report.additional_culprit_sets {
            all_found.extend(extra);
        }
        all_found.sort();
        assert_eq!(all_found, vec![3, 7]);
        assert!(report.clean_rest_verdict.is_fail());
    }
}
