//! 候選產生的常駐無狀態 worker pool。
//!
//! 只有模糊音變體解碼會進來這裡：每個任務拿到自己的讀音、`Arc` 詞典、
//! `Arc` 語言模型與成本參數，回傳一個候選；不碰 [`super::Session`]，也不
//! 共享可變狀態。結果依任務索引排回原順序，呼叫端再照序列版規則去重與
//! 穩定排序，因此輸出與單執行緒完全相同。
//!
//! 執行緒在第一次真的需要平行時才建立，大小是
//! `min(4, 可用核心數 - 1)`，至少 1。任務太短或 pool 已有工作時直接回
//! `None`，呼叫端改走原本的序列路徑，不排隊等一個比計算更貴的任務。

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use crate::candidate::{Candidate, CandidateSource};
use crate::decode::Locks;
use crate::lattice::{InMemoryLexicon, Lattice, Lexicon};
use crate::score::{ScoreContext, ZhLm};

use crate::engine::zh_candidates::{zh_decoder, zh_scorer};

/// 每個任務預估超過這個微秒數才值得平行；比 pool 來回成本短的任務留在
/// 序列路徑。
const MIN_TASK_MICROS: u64 = 50;

/// 整批預估低於這個微秒數也不送 pool。尾巴視窗常常只有 2 個變體、1～2 個
/// 音節，排程喚醒會比直接序列解還貴。
const MIN_BATCH_MICROS: u64 = 1600;

/// 單一音節的粗估成本。release 實測一音節模糊音解碼含建詞格約 70µs，
/// 但排程與喚醒固定成本會吃掉大半；用 30µs 讓一音節任務留在序列路徑。
const ESTIMATED_MICROS_PER_SYLLABLE: u64 = 30;

/// 兩音節以上的粗估成本；含建詞格約 70µs × 音節數。
const ESTIMATED_MICROS_PER_LONG_SYLLABLE: u64 = 70;

/// pool 最多幾個執行緒。
const MAX_WORKERS: usize = 4;

static FUZZY_CALLS: AtomicUsize = AtomicUsize::new(0);
static POOL_CREATIONS: AtomicUsize = AtomicUsize::new(0);
static PARALLEL_BATCHES: AtomicUsize = AtomicUsize::new(0);
static PARALLEL_JOBS: AtomicUsize = AtomicUsize::new(0);
static SERIAL_FALLBACKS: AtomicUsize = AtomicUsize::new(0);

/// 候選 worker pool 的累計統計。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CandidateParallelStats {
    /// 模糊音候選計算次數（含快取未命中的序列與平行路徑）。
    pub fuzzy_calls: usize,
    /// pool 建立次數；一般行程只會是 0 或 1。
    pub pool_creations: usize,
    /// 真的送進 pool 的批次數。
    pub parallel_batches: usize,
    /// 真的送進 pool 的任務數。
    pub parallel_jobs: usize,
    /// 改走序列路徑的次數（任務太短、pool 忙或沒有多個變體）。
    pub serial_fallbacks: usize,
}

/// 目前行程的候選平行統計。
pub fn candidate_parallel_stats() -> CandidateParallelStats {
    CandidateParallelStats {
        fuzzy_calls: FUZZY_CALLS.load(Ordering::Relaxed),
        pool_creations: POOL_CREATIONS.load(Ordering::Relaxed),
        parallel_batches: PARALLEL_BATCHES.load(Ordering::Relaxed),
        parallel_jobs: PARALLEL_JOBS.load(Ordering::Relaxed),
        serial_fallbacks: SERIAL_FALLBACKS.load(Ordering::Relaxed),
    }
}

pub(crate) fn note_fuzzy_call() {
    FUZZY_CALLS.fetch_add(1, Ordering::Relaxed);
}

fn note_fallback() {
    SERIAL_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

/// 一個模糊音變體的完整輸入；全部是 owned 或不可變共用資料。
struct Task {
    index: usize,
    variant: Vec<String>,
    original: String,
    lexicon: Arc<InMemoryLexicon>,
    lm: Option<Arc<ZhLm>>,
    ctx: Arc<ScoreContext>,
    /// 變體 0 就是原讀音；序列版不重解，平行版也直接跳過。
    skip: bool,
}

/// 一個任務的結果，由 worker 寫回對應索引。
struct Batch {
    state: Mutex<BatchState>,
    done: Condvar,
}

struct BatchState {
    results: Vec<Option<Candidate>>,
    remaining: usize,
    poisoned: bool,
}

impl Batch {
    fn new(count: usize) -> Self {
        Self {
            state: Mutex::new(BatchState {
                results: (0..count).map(|_| None).collect(),
                remaining: count,
                poisoned: false,
            }),
            done: Condvar::new(),
        }
    }

    fn finish(&self, index: usize, candidate: Option<Candidate>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = state.results.get_mut(index) {
            *slot = candidate;
        }
        state.remaining = state.remaining.saturating_sub(1);
        self.done.notify_all();
    }

    fn poison(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.poisoned = true;
        state.remaining = state.remaining.saturating_sub(1);
        self.done.notify_all();
    }

    /// 等所有任務完成；任一 worker panic 時回 `None`，呼叫端重跑序列版。
    fn wait(&self) -> Option<Vec<Option<Candidate>>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.remaining > 0 {
            state = self
                .done
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if state.poisoned {
            return None;
        }
        Some(std::mem::take(&mut state.results))
    }
}

struct Job {
    task: Task,
    batch: Arc<Batch>,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    ready: Condvar,
    stopping: AtomicBool,
    /// 已送出、尚未完成的任務數；非 0 代表 pool 正在忙。
    in_flight: AtomicUsize,
    /// 已離開 worker 迴圈的執行緒數；Drop 後用來確認 join 真的結束。
    exited: AtomicUsize,
}

/// 常駐 worker pool。
pub(super) struct CandidatePool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl CandidatePool {
    /// 建立指定數量的 worker；全部建立失敗時回 `None`。
    fn start(workers: usize) -> Option<Arc<Self>> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            stopping: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            exited: AtomicUsize::new(0),
        });
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let shared = Arc::clone(&shared);
            match thread::Builder::new()
                .name(format!("jc-cand-{index}"))
                .spawn(move || worker_loop(shared))
            {
                Ok(handle) => handles.push(handle),
                Err(err) => {
                    log::warn!("候選 worker 建立失敗（第 {index} 個）：{err}");
                    break;
                }
            }
        }
        if handles.is_empty() {
            return None;
        }
        Some(Arc::new(Self {
            shared,
            workers: handles,
        }))
    }

    /// 送出整批任務；pool 已有工作或停止中時回 `None`。
    fn dispatch(&self, tasks: Vec<Task>) -> Option<Arc<Batch>> {
        let count = tasks.len();
        if count == 0 {
            return None;
        }
        if self
            .shared
            .in_flight
            .compare_exchange(0, count, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        if self.shared.stopping.load(Ordering::Acquire) {
            self.shared.in_flight.fetch_sub(count, Ordering::AcqRel);
            return None;
        }
        let batch = Arc::new(Batch::new(count));
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for task in tasks {
                queue.push_back(Job {
                    task,
                    batch: Arc::clone(&batch),
                });
            }
        }
        self.shared.ready.notify_all();
        Some(batch)
    }
}

impl Drop for CandidatePool {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.shared.ready.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut queue = shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if shared.stopping.load(Ordering::Acquire) {
                    shared.exited.fetch_add(1, Ordering::AcqRel);
                    return;
                }
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                queue = shared
                    .ready
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if job.task.skip {
                return None;
            }
            let task = &job.task;
            decode_variant(
                &task.variant,
                &task.original,
                task.lexicon.as_ref(),
                task.lm.as_deref(),
                task.ctx.as_ref(),
            )
        }));
        match outcome {
            Ok(candidate) => job.batch.finish(job.task.index, candidate),
            Err(_) => job.batch.poison(),
        }
        shared.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 解一個模糊音變體；worker 每次自己建立 decoder。
pub(super) fn decode_variant(
    variant: &[String],
    original: &str,
    lexicon: &InMemoryLexicon,
    lm: Option<&ZhLm>,
    ctx: &ScoreContext,
) -> Option<Candidate> {
    let scorer = zh_scorer(ctx, lm);
    let decoder = zh_decoder(lexicon, ctx, scorer.as_ref());
    decode_variant_with(&decoder, variant, original, lexicon)
}

/// 用既有 decoder 解一個變體；序列路徑只建立一次 decoder，行為與舊版相同。
pub(crate) fn decode_variant_with(
    decoder: &crate::decode::Decoder<'_>,
    variant: &[String],
    original: &str,
    lexicon: &InMemoryLexicon,
) -> Option<Candidate> {
    let units: Vec<&str> = variant.iter().map(String::as_str).collect();
    let lattice = Lattice::build(&units, lexicon, decoder.ctx).ok()?;
    let (segs, cost) = decoder.best(&lattice, &Locks::new(), false);
    let text: String = segs.iter().map(|seg| seg.word.as_str()).collect();
    if text.is_empty() || text == variant.join("") {
        return None;
    }
    let reading = lexicon
        .surface_reading(&text)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{original}?"));
    Some(
        Candidate::new(text, reading, cost, CandidateSource::Lexicon)
            // 變體涵蓋整個視窗的讀音；`start` 相對這個視窗，呼叫端接回
            // 整段 run 時會再蓋成整段範圍。
            .with_span(variant.len())
            .with_start(0)
            .with_language(crate::candidate::LanguageId::Zh),
    )
}

fn worker_count() -> usize {
    let cores = thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    cores.saturating_sub(1).clamp(1, MAX_WORKERS)
}

fn pool() -> Option<&'static Arc<CandidatePool>> {
    static POOL: OnceLock<Option<Arc<CandidatePool>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let pool = CandidatePool::start(worker_count());
        if pool.is_some() {
            POOL_CREATIONS.fetch_add(1, Ordering::Relaxed);
        }
        pool
    })
    .as_ref()
}

/// 嘗試平行解一組模糊音變體；不值得或 pool 忙時回 `None`。
///
/// 回傳值與 `variants` 等長，每個位置是該變體的最佳候選（或 `None`）。
/// 呼叫端仍要照序列版順序去重與排序。
pub(crate) fn try_decode_variants(
    variants: &[Vec<String>],
    original: &str,
    lexicon: &Arc<InMemoryLexicon>,
    lm: Option<&Arc<ZhLm>>,
    ctx: &ScoreContext,
) -> Option<Vec<Option<Candidate>>> {
    if variants.len() < 2 {
        note_fallback();
        return None;
    }
    let syllables = variants.first().map(Vec::len).unwrap_or(0) as u64;
    let task_micros = if syllables <= 1 {
        ESTIMATED_MICROS_PER_SYLLABLE
    } else {
        syllables.saturating_mul(ESTIMATED_MICROS_PER_LONG_SYLLABLE)
    };
    if task_micros < MIN_TASK_MICROS
        || task_micros.saturating_mul(variants.len() as u64) < MIN_BATCH_MICROS
    {
        note_fallback();
        return None;
    }
    let Some(pool) = pool() else {
        note_fallback();
        return None;
    };
    let ctx = Arc::new(ctx.clone());
    let tasks: Vec<Task> = variants
        .iter()
        .enumerate()
        .map(|(index, variant)| Task {
            index,
            variant: variant.clone(),
            original: original.to_string(),
            lexicon: Arc::clone(lexicon),
            lm: lm.cloned(),
            ctx: Arc::clone(&ctx),
            skip: index == 0,
        })
        .collect();
    let batch = match pool.dispatch(tasks) {
        Some(batch) => batch,
        None => {
            note_fallback();
            return None;
        }
    };
    PARALLEL_BATCHES.fetch_add(1, Ordering::Relaxed);
    PARALLEL_JOBS.fetch_add(variants.len(), Ordering::Relaxed);
    let results = batch.wait();
    if results.is_none() {
        note_fallback();
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::LexEntry;

    fn task(index: usize, reading: &str, lexicon: &Arc<InMemoryLexicon>) -> Task {
        Task {
            index,
            variant: vec![reading.to_string()],
            original: reading.to_string(),
            lexicon: Arc::clone(lexicon),
            lm: None,
            ctx: Arc::new(ScoreContext::default()),
            skip: false,
        }
    }

    #[test]
    fn test_pool_dispatches_in_index_order_and_joins_on_drop() {
        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("甲", "ㄐㄧㄚˇ", 1, 0));
        lexicon.push(LexEntry::new("乙", "ㄧˇ", 1, 0));
        let lexicon = Arc::new(lexicon);
        let pool = CandidatePool::start(2).expect("建立 pool");
        let shared = Arc::clone(&pool.shared);
        // 兩個任務用不同讀音，結果不會被去重。
        let tasks = vec![task(0, "ㄐㄧㄚˇ", &lexicon), task(1, "ㄧˇ", &lexicon)];
        let batch = pool.dispatch(tasks).expect("送出批次");
        let results = batch.wait().expect("批次完成");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].as_ref().map(|c| c.surface.as_str()), Some("甲"));
        assert_eq!(results[1].as_ref().map(|c| c.surface.as_str()), Some("乙"));
        assert_eq!(shared.exited.load(Ordering::Acquire), 0);
        drop(pool);
        assert_eq!(
            shared.exited.load(Ordering::Acquire),
            2,
            "worker 必須在 Drop 時結束"
        );
    }
}
