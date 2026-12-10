//! 隨機按鍵序列的行為 golden。
//!
//! Phase 4c 要把 `zh_lane`／`ja_run` 的路由搬進 Router；搬按鍵分派之前沒有
//! 逐鍵比對的安全網（shadow 已刪），所以先把**現在**疊在同一份資料根上的
//! 行為凍結下來：
//!
//! * 固定 seed 的自製 PRNG（xorshift64*，不用 rand crate）產生 300 條
//!   按鍵序列，每條 5–40 鍵；
//! * 鍵的集合涵蓋注音四類鍵（聲母／介音／韻母／聲調，走標準大千排列的
//!   字母、數字與 `, . / ; -` 鍵）、大小寫字母（小寫、裸大寫、Shift＋小寫）、
//!   空白、Enter、Backspace、方向鍵（左右上下）、Escape、數字與標點；
//! * 每三分之一條是「選字序列」：先打 1–3 個完整注音符號，再按 Down 數次
//!   後按 Enter，最後接隨機按鍵；
//! * 模式固定 `Mode::Mixed`、`ja_neural` 關閉（避免非同步影響）；
//! * 逐鍵記錄 preedit、游標（UTF-16 與 rune）、這一鍵直接送出的文字，以及
//!   handled（鏡像 `ht-engine` 的 `apply_key`，含候選窗 Enter 與局部選字
//!   的立即送出）；
//! * 序列結束記錄累計左文、最後一次 `commit()` 的結果，以及最後的完整
//!   候選清單（照順序，每筆 `surface` 與 `cost`）。
//!
//! 產生與比對：
//!
//! ```text
//! HT_BLESS=1 cargo nextest run -p ht-core --test keys_fuzz_golden   # 重新產生
//! cargo nextest run -p ht-core --test keys_fuzz_golden              # 比對
//! ```
//!
//! 資料（`build-zh`、`build-zh-bigram`、`english`、日文 pack）不存在時整支
//! 測試跳過，照既有 ht-core 測試的 pattern 走 `ht_testdata::report_missing`，
//! 不 panic。
//!
//! 這個 fixture 凍結的是 ht-core 的統計路徑：沒有載入 zh-select 模型、沒有
//! 日文神經重排（`ja_neural` 明確關閉），逐鍵預覽走 ja_live 的同步推斷，
//! 所以同一份資料根、同一份程式重跑會逐位元相同。`max_candidates` 設 20，
//! 控制候選清單的體積；上限只截斷尾端，不改變排序。

use std::panic;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};

use ht_core::ja::decode::JaDecoder;
use ht_core::key::Key;
use ht_core::mixed::English;
use ht_core::score::ScoreContext;
use ht_core::session::{Session, SessionConfig};
use ht_core::{KeyCode, Mode, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod support;

/// fixture 格式版號；欄位形狀改變時遞增。
const GOLDEN_VERSION: u32 = 1;

/// PRNG 固定 seed。
const SEED: u64 = 0x5EED_2026;

/// 序列條數。
const SEQUENCE_COUNT: usize = 300;

/// 每條序列長度下限（含）。
const LENGTH_MIN: usize = 5;

/// 每條序列長度上限（含）。
const LENGTH_MAX: usize = 40;

/// 候選數上限；只截斷尾端，不改變排序。
const MAX_CANDIDATES: usize = 20;

// ---------------------------------------------------------------------------
// panic 擷取
// ---------------------------------------------------------------------------

/// 最近一次 panic 的（訊息、位置）；每個序列開跑前清空、跑後讀取。
static PANIC_SLOT: Mutex<Option<(String, String)>> = Mutex::new(None);

/// 序列重播（`catch_unwind`）進行中旗標。重播裡的 panic 是已知 bug 序列預期的，
/// 只擷取不印；重播外的 panic（例如 [`compare_case`] 的紅燈 diff）照常印出，
/// 讓黃金紅燈時看得到原因。
static IN_REPLAY: AtomicBool = AtomicBool::new(false);

/// panic hook 只裝一次；串接預設 hook：重播外照常印、重播中只擷取。
static HOOK: Once = Once::new();

fn ensure_panic_hook() {
    HOOK.call_once(|| {
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            let location = match info.location() {
                Some(loc) => normalize_location(loc.file(), loc.line()),
                None => "unknown".to_string(),
            };
            if let Ok(mut slot) = PANIC_SLOT.lock() {
                *slot = Some((message, location));
            }
            // 重播外交給預設 hook 印出（紅燈原因看得到）；重播中安靜。
            if !IN_REPLAY.load(Ordering::Relaxed) {
                default(info);
            }
        }));
    });
}

/// 把 panic 位置正規化成 `crates/<crate>/src/...:<line>`。
///
/// rustc 嵌進位元檔的是編譯時的絕對路徑；mbx 共用快取可能來自其他 worktree，
/// 絕對路徑不穩。只取 `crates/` 起的後綴，跨 worktree、跨機器都相同。
fn normalize_location(file: &str, line: u32) -> String {
    let stable = match file.find("crates/") {
        Some(index) => &file[index..],
        None => file,
    };
    format!("{stable}:{line}")
}

/// 清空 panic 擷取槽；回傳之後用 [`take_panic`] 讀。
fn clear_panic() {
    if let Ok(mut slot) = PANIC_SLOT.lock() {
        *slot = None;
    }
}

/// 讀取並清空最近一次 panic 的（訊息、位置）；沒有 panic 時回傳 `None`。
fn take_panic() -> Option<(String, String)> {
    let mut slot = PANIC_SLOT.lock().unwrap_or_else(|err| err.into_inner());
    slot.take()
}

// ---------------------------------------------------------------------------
// 固定 seed 的自製 PRNG
// ---------------------------------------------------------------------------

/// xorshift64*：狀態不得為 0，乘數取任意奇數常數。
///
/// 不用 rand crate，避免依賴與版本差異；全部運算明確 wrapping，debug 與
/// release 同值，跨平台逐位元相同。
struct Prng(u64);

impl Prng {
    fn new(seed: u64) -> Self {
        // 狀態 0 是不動點；或上 1 保證非零。
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// `0..n` 的均勻整數；`n` 需大於 0。
    fn below(&mut self, n: usize) -> usize {
        debug_assert!(n > 0);
        (self.next_u64() % n as u64) as usize
    }

    /// 從切片取一個元素。
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

// ---------------------------------------------------------------------------
// 按鍵與鍵集合
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    /// 可列印字元；`bool` 是 Shift 是否按著。
    Char(char, bool),
    /// 具名鍵。
    Named(KeyCode),
}

impl Tok {
    /// fixture 裡的可讀標籤；特殊鍵寫成 `<space>`、`<down>`、`<S-a>` 之類。
    fn label(self) -> String {
        match self {
            Tok::Char(ch, false) => ch.to_string(),
            Tok::Char(ch, true) => format!("<S-{ch}>"),
            Tok::Named(code) => match code {
                KeyCode::Space => "<space>".to_string(),
                KeyCode::Enter => "<enter>".to_string(),
                KeyCode::Backspace => "<backspace>".to_string(),
                KeyCode::ArrowLeft => "<left>".to_string(),
                KeyCode::ArrowRight => "<right>".to_string(),
                KeyCode::Up => "<up>".to_string(),
                KeyCode::Down => "<down>".to_string(),
                KeyCode::Escape => "<esc>".to_string(),
                other => panic!("未實作的按鍵標籤：{other:?}"),
            },
        }
    }

    fn key(self) -> Key {
        match self {
            // Shift＋小寫按 0c 協定編成「小寫鍵碼＋Shift」，與外殼一致。
            Tok::Char(ch, shift) => Key::char(ch, shift),
            Tok::Named(code) => Key::new(code, None, false),
        }
    }
}

/// 完整隨機鍵集合。
///
/// 注音鍵走標準（大千）排列的實體鍵（`zh::keyboard::STANDARD_KEYS`）：
///
/// * 聲母：`1 q a z 2 w s x e d c r f v 5 t g b y h n`
/// * 介音：`u j m`
/// * 韻母：`8 i k , 9 o l . 0 p ; / -`
/// * 聲調：`6 3 4 7` 與空白鍵（ˉ）
///
/// 字母全部是注音鍵，所以小寫字母同時覆蓋「注音鍵」與「大小寫」的兩項；
/// 裸大寫（無 Shift）走字面路徑，Shift＋小寫走風格路徑，兩種大寫編碼都收。
/// 數字 0–9 全部是注音鍵（聲調／韻母／聲母）。標點除了注音用掉的
/// `, . / ; -`，收其余常見標點與反引號（前導控制）。
fn full_key_set() -> Vec<Tok> {
    let mut set = Vec::new();
    // 小寫字母：注音鍵（聲母／介音／韻母）與羅馬字。
    for ch in 'a'..='z' {
        set.push(Tok::Char(ch, false));
    }
    // 數字：注音聲調／韻母／聲母鍵。
    for ch in '0'..='9' {
        set.push(Tok::Char(ch, false));
    }
    // 裸大寫字母：沒有 Shift 的大寫，走字面路徑。
    for ch in 'A'..='Z' {
        set.push(Tok::Char(ch, false));
    }
    // Shift＋小寫字母：另一種大寫編碼，走風格路徑。
    for ch in 'a'..='z' {
        set.push(Tok::Char(ch, true));
    }
    // 注音用掉的標點鍵（韻母）。
    for ch in [',', '.', '/', ';', '-'] {
        set.push(Tok::Char(ch, false));
    }
    // 其余標點與前導反引號。
    for ch in "<>?:\"!~[]{}'\\()&^_=+%#$@`".chars() {
        set.push(Tok::Char(ch, false));
    }
    // 具名鍵：空白、Enter、Backspace、方向鍵、Escape。
    for code in [
        KeyCode::Space,
        KeyCode::Enter,
        KeyCode::Backspace,
        KeyCode::ArrowLeft,
        KeyCode::ArrowRight,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Escape,
    ] {
        set.push(Tok::Named(code));
    }
    set
}

/// 選字序列用的完整注音符號按鍵序列（標準排列）。
///
/// 每項都是「聲母＋（介音）＋韻母＋聲調」的完整音節按鍵，讓 Down／Enter
/// 有候選窗可操作。前六項是 `zh::keyboard` 回合測試用的音節；其餘依同一
/// 張鍵表構成（5=ㄓ j=ㄨ /=ㄥ 6=ˊ 之類）。
const SELECT_SYLLABLES: [&str; 12] = [
    "fup ", // ㄑㄧㄣˉ
    "y3",   // ㄗˇ
    "ru/3", // ㄐㄧㄥˇ
    "2j/4", // ㄉㄨㄥˋ
    "a87",  // ㄇㄚ˙
    "t ",   // ㄔˉ
    "5j/6", // ㄓㄨㄥˊ
    "1o3",  // ㄅㄟˇ
    "xul4", // ㄌㄧㄠˋ
    "g/4",  // ㄕㄥˋ
    "c87",  // ㄏㄚ˙
    "ej96", // ㄍㄨㄞˊ
];

/// 序列的形狀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// 全程隨機按鍵。
    Random,
    /// 固定「打注音符號 → Down → Enter」，最後接隨機按鍵。
    Select,
}

impl Shape {
    fn as_str(self) -> &'static str {
        match self {
            Shape::Random => "random",
            Shape::Select => "select",
        }
    }
}

/// 產生全部序列；固定 seed，兩次呼叫逐鍵相同。
fn sequences() -> Vec<(String, Shape, Vec<Tok>)> {
    let mut prng = Prng::new(SEED);
    let set = full_key_set();
    let mut out = Vec::with_capacity(SEQUENCE_COUNT);
    for index in 0..SEQUENCE_COUNT {
        // 每三分之一條是選字序列。
        let shape = if index % 3 == 2 {
            Shape::Select
        } else {
            Shape::Random
        };
        let drawn = LENGTH_MIN + prng.below(LENGTH_MAX - LENGTH_MIN + 1);
        let mut keys = Vec::new();
        if shape == Shape::Select {
            // 1–3 個完整音節。
            let syllables = 1 + prng.below(3);
            for _ in 0..syllables {
                let syl = *prng.pick(&SELECT_SYLLABLES);
                keys.extend(syllable_toks(syl));
            }
            // Down 數次後 Enter：選字序列一定要出現「Down 再 Enter」。
            let downs = 1 + prng.below(3);
            for _ in 0..downs {
                keys.push(Tok::Named(KeyCode::Down));
            }
            keys.push(Tok::Named(KeyCode::Enter));
        }
        // 選字序列的固定前綴可能超過抽到的長度；長度是目標不是上限，
        // 不能截斷前綴（會把 Enter 截掉）。
        let total = drawn.max(keys.len());
        while keys.len() < total {
            keys.push(*prng.pick(&set));
        }
        out.push((format!("seq-{index:03}"), shape, keys));
    }
    out
}

/// 注音符號按鍵序列轉成 Tok；空白鍵是一聲鍵，用具名鍵送（與外殼一致）。
fn syllable_toks(syl: &str) -> Vec<Tok> {
    syl.chars()
        .map(|ch| {
            if ch == ' ' {
                Tok::Named(KeyCode::Space)
            } else {
                Tok::Char(ch, false)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// session
// ---------------------------------------------------------------------------

struct Context {
    zh: &'static support::ZhFixture,
    ja: Arc<JaDecoder>,
    english: Arc<English>,
}

fn context() -> Option<Context> {
    let Some(zh) = support::zh_fixture() else {
        ht_testdata::report_missing("缺少 build-zh 或 build-zh-bigram 注音資料包");
        return None;
    };
    let Some(decoder) = support::ja_decoder_copy() else {
        ht_testdata::report_missing(&format!("缺少測試資料：{}", support::JA_PACK));
        return None;
    };
    let Some(english_dir) = ht_testdata::path(ht_core::mixed::ENGLISH_PACK_SUBDIR) else {
        ht_testdata::report_missing("缺少 english/ 英文資料包");
        return None;
    };
    Some(Context {
        zh,
        ja: Arc::new(decoder.with_particle_rewrite(true)),
        english: english(&english_dir),
    })
}

/// 共用英文詞表；整個 test binary 只載入一次。
fn english(dir: &Path) -> Arc<English> {
    static CACHE: OnceLock<Arc<English>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            English::load_from(dir)
                .map(Arc::new)
                .unwrap_or_else(|err| panic!("english/ 資料包載入失敗：{err}"))
        })
        .clone()
}

fn new_session(ctx: &Context) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = MAX_CANDIDATES;
    config.zh_lexicon = Some(Arc::clone(&ctx.zh.lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::clone(&ctx.zh.lm));
    config.english = Some(Arc::clone(&ctx.english));
    config.ja = Some(Arc::clone(&ctx.ja));
    // 逐字変換開著、deferred sentence 預覽同步輸出；時間參數不影響 preedit。
    config.ja_live.enabled = true;
    // ja_neural 明確關閉：不呼叫神經模型，避免非同步影響。
    config.ja_neural.enabled = false;
    Session::new(config)
}

fn fixture_config() -> FixtureConfig {
    FixtureConfig {
        mode: "mixed".to_string(),
        seed: format!("{SEED:#010X}"),
        sequence_count: SEQUENCE_COUNT,
        length_min: LENGTH_MIN,
        length_max: LENGTH_MAX,
        max_candidates: MAX_CANDIDATES,
        zh_lexicon: "build-zh".to_string(),
        zh_bigram: "build-zh-bigram".to_string(),
        english: "english".to_string(),
        ja_pack: support::JA_PACK.to_string(),
        ja_particle_rewrite: true,
        ja_live: true,
        ja_neural: false,
        zh_select_model: false,
    }
}

// ---------------------------------------------------------------------------
// 產生
// ---------------------------------------------------------------------------

/// 對 session 套用一鍵；鏡像 `ht-engine` 的 `apply_key`（Alt 分支略，這支
/// golden 不會產生 Alt 鍵）。
///
/// 回傳（這鍵完全套用後的快照、這一鍵直接送出的文字、handled）。這一鍵
/// 直接送出時，快照是 commit 後的快照；handled 與引擎給外殼的值一致：
/// 沒有組字也沒改變任何可見狀態的鍵（方向鍵、空組字的 Backspace 等）回
/// `false`，其餘回 `true`。
fn press_one(session: &mut Session, key: Key) -> (Snapshot, String, bool) {
    let enters = key.code == KeyCode::Enter;
    let tab = key.code == KeyCode::Tab;
    let before = session.snapshot();
    let composing = before.composing();
    let deleting = matches!(key.code, KeyCode::Backspace | KeyCode::Delete);
    let snapshot = session.press(key);
    if tab && !session.last_key_consumed() {
        return (snapshot, String::new(), false);
    }
    if enters {
        // 候選窗開著時的 Enter 只套用高亮候選、關窗，組字還留著。
        if snapshot.composing() {
            return (snapshot, String::new(), true);
        }
        let text = session.commit();
        if !text.is_empty() {
            return (session.snapshot(), text, true);
        }
        if composing {
            return (snapshot, String::new(), true);
        }
    }
    if composing && deleting {
        return (snapshot, String::new(), true);
    }
    // 直接送出的按鍵（Shift＋符號、選單候選、局部選字）在核心已排進待
    // 提交區；引擎要立即送走。
    if !enters && session.has_pending_commit() && !snapshot.composing() {
        let text = session.commit();
        if !text.is_empty() {
            return (session.snapshot(), text, true);
        }
    }
    if !enters && session.has_pending_commit() && session.pending_commit_keeps_composition() {
        let text = session.commit();
        if !text.is_empty() {
            return (session.snapshot(), text, true);
        }
    }
    // 沒有組字、這一鍵也沒讓畫面進入組字或改變任何可見狀態就交還外殼。
    if !composing && !snapshot.composing() && snapshot == before {
        return (snapshot, String::new(), false);
    }
    (snapshot, String::new(), true)
}

/// 逐鍵重播；回傳每一鍵之後的狀態。
fn replay(session: &mut Session, tokens: &[Tok]) -> Vec<Step> {
    let mut steps = Vec::with_capacity(tokens.len());
    for token in tokens {
        let (snapshot, committed, handled) = press_one(session, token.key());
        steps.push(Step {
            preedit: snapshot.preedit,
            cursor_utf16: snapshot.cursor_utf16,
            cursor_rune: snapshot.cursor_rune,
            committed,
            handled,
        });
    }
    steps
}

/// 已知問題註解的骨架；寫進 fixture 頂端，並補上實際 panic 的案例 id。
const KNOWN_BUG_NOTE: &str =
    "以下案例記錄到 production panic（status: \"panic\"）：Mode::Mixed 下 \
render_latin_plans（crates/ht-core/src/session/mixed.rs）用過期的 literal_spans 位移切字串越界，\
base 018689a 即存在、與路由無關。修好後這些案例會變成「實際不 panic 但 fixture 說 panic」→ \
測試紅，用 HT_BLESS=1 重產（重產後沒有 panic 案例，本註解會自動清空）。";

/// 產生單一案例；整段重播包在 `catch_unwind`，Production 崩潰時記成 `status: "panic"`。
///
/// panic 的訊息與位置由 [`ensure_panic_hook`] 攔下；位置正規化成跨 worktree 穩定
/// 的 `crates/...:<line>`。正常案例則記錄完整的逐鍵輸出與最後結果。
fn generate_case(ctx: &Context, id: &str, shape: Shape, tokens: &[Tok]) -> Case {
    let keys = tokens.iter().map(|token| token.label()).collect::<Vec<_>>();
    ensure_panic_hook();
    clear_panic();
    // 重播中的 panic 是已知 bug 序列預期的：hook 只擷取不印，紅燈時才看得到別因。
    IN_REPLAY.store(true, Ordering::Relaxed);
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        let mut session = new_session(ctx);
        let steps = replay(&mut session, tokens);
        let left = session.committed().to_string();
        let candidates = session
            .candidates()
            .iter()
            .map(|candidate| CandidateRec {
                surface: candidate.surface.clone(),
                cost: candidate.cost,
            })
            .collect::<Vec<_>>();
        // 序列結束後的 commit：取走待提交或把組字收成送出文字。
        let final_commit = session.commit();
        (steps, left, final_commit, candidates)
    }));
    IN_REPLAY.store(false, Ordering::Relaxed);
    let panic_info = take_panic();
    match result {
        Ok((steps, left, final_commit, candidates)) => Case {
            id: id.to_string(),
            shape: shape.as_str().to_string(),
            keys,
            status: "ok".to_string(),
            panic_message: String::new(),
            panic_location: String::new(),
            steps,
            left,
            final_commit,
            candidates,
        },
        Err(_) => {
            let (message, location) =
                panic_info.unwrap_or_else(|| ("unknown panic".to_string(), "unknown".to_string()));
            eprintln!(
                "已知 production bug：{id} 如預期 panic（見 fixture note）：{message} @ {location}"
            );
            Case {
                id: id.to_string(),
                shape: shape.as_str().to_string(),
                keys,
                status: "panic".to_string(),
                panic_message: message,
                panic_location: location,
                steps: Vec::new(),
                left: String::new(),
                final_commit: String::new(),
                candidates: Vec::new(),
            }
        }
    }
}

fn generate(ctx: &Context) -> Golden {
    let cases: Vec<Case> = sequences()
        .iter()
        .map(|(id, shape, tokens)| generate_case(ctx, id, *shape, tokens))
        .collect();
    // 註解隨實際 panic 的案例走；沒有 panic 案例時清空，修好 bug 重產後不會留誤導。
    let panicked: Vec<&str> = cases
        .iter()
        .filter(|case| case.status == "panic")
        .map(|case| case.id.as_str())
        .collect();
    let note = if panicked.is_empty() {
        String::new()
    } else {
        format!("{} panic 案例：{}。", KNOWN_BUG_NOTE, panicked.join("、"))
    };
    Golden {
        version: GOLDEN_VERSION,
        note,
        config: fixture_config(),
        cases,
    }
}

// ---------------------------------------------------------------------------
// fixture 結構
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Golden {
    version: u32,
    /// 已知問題註解；fixture 頂端隨帶，讓讀 fixture 的人不必翻測試檔。
    note: String,
    /// 產生這份 fixture 的 session 設定與 PRNG 參數；設定一變，比對就會指出來。
    config: FixtureConfig,
    cases: Vec<Case>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FixtureConfig {
    mode: String,
    /// PRNG 固定 seed。
    seed: String,
    sequence_count: usize,
    length_min: usize,
    length_max: usize,
    max_candidates: usize,
    zh_lexicon: String,
    zh_bigram: String,
    english: String,
    ja_pack: String,
    ja_particle_rewrite: bool,
    ja_live: bool,
    ja_neural: bool,
    zh_select_model: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Case {
    id: String,
    /// 序列形狀：`random` 或 `select`。
    shape: String,
    /// 逐鍵輸入；特殊鍵寫成 `<space>`、`<down>`、`<S-a>` 之類。
    keys: Vec<String>,
    /// 這條序列是否跑完：`ok` 正常，`panic` Production 程式崩潰（已知 bug）。
    status: String,
    /// panic 訊息；`status` 為 `ok` 時是空字串。
    panic_message: String,
    /// panic 位置（`crates/...:<line>`，跨 worktree 穩定）；`status` 為 `ok` 時是空字串。
    panic_location: String,
    /// 每一鍵之後的狀態（已套用這一鍵直接送出的文字）；`panic` 時是空清單。
    steps: Vec<Step>,
    /// 整串輸入後累計送出的左文；`panic` 時是空字串。
    left: String,
    /// 序列結束後 `commit()` 送出的文字；`panic` 時是空字串。
    final_commit: String,
    /// 最後的完整候選清單（最後一次 commit 之前），照 session 給的順序；`panic` 時是空清單。
    candidates: Vec<CandidateRec>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Step {
    preedit: String,
    cursor_utf16: usize,
    cursor_rune: usize,
    /// 這一鍵直接送出的文字；沒有直接送出時是空字串。
    committed: String,
    /// 引擎有沒有吃掉這一鍵（鏡像 `ht-engine` 的 `apply_key`）。
    handled: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CandidateRec {
    surface: String,
    cost: i32,
}

// ---------------------------------------------------------------------------
// fixture 存取與比對
// ---------------------------------------------------------------------------

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("keys_fuzz_golden.json")
}

fn blessed() -> bool {
    std::env::var_os("HT_BLESS").is_some()
}

fn write_fixture(golden: &Golden) {
    let path = fixture_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建立 fixtures 目錄");
    }
    let mut json = serde_json::to_string_pretty(golden).expect("序列化 keys fuzz golden");
    json.push('\n');
    std::fs::write(&path, json).expect("寫入 keys fuzz golden");
    let keys: usize = golden.cases.iter().map(|case| case.keys.len()).sum();
    let candidates: usize = golden.cases.iter().map(|case| case.candidates.len()).sum();
    eprintln!(
        "已更新 keys fuzz golden：{}（{} 個案例、{keys} 個按鍵、{candidates} 個候選）",
        path.display(),
        golden.cases.len()
    );
}

fn load_fixture() -> &'static Golden {
    static CACHE: OnceLock<Golden> = OnceLock::new();
    CACHE.get_or_init(|| {
        let path = fixture_path();
        let raw = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "讀 keys fuzz golden {} 失敗：{err}；用 HT_BLESS=1 重新產生",
                path.display()
            )
        });
        serde_json::from_str(&raw).expect("解析 keys fuzz golden")
    })
}

/// 找第一個不同的位置；回傳人類可讀的路徑與兩邊的值。
fn first_difference(path: &str, want: &Value, got: &Value) -> Option<String> {
    match (want, got) {
        (Value::Object(want_map), Value::Object(got_map)) => {
            for (key, want_value) in want_map {
                let Some(got_value) = got_map.get(key) else {
                    return Some(format!("{path}.{key}：fixture 有，實際沒有"));
                };
                if let Some(diff) =
                    first_difference(&format!("{path}.{key}"), want_value, got_value)
                {
                    return Some(diff);
                }
            }
            for key in got_map.keys() {
                if !want_map.contains_key(key) {
                    return Some(format!("{path}.{key}：實際有，fixture 沒有"));
                }
            }
            None
        }
        (Value::Array(want_items), Value::Array(got_items)) => {
            if want_items.len() != got_items.len() {
                return Some(format!(
                    "{path}：長度 fixture {} ≠ 實際 {}（順序或數量改變）",
                    want_items.len(),
                    got_items.len()
                ));
            }
            for (index, (want_item, got_item)) in want_items.iter().zip(got_items).enumerate() {
                if let Some(diff) =
                    first_difference(&format!("{path}[{index}]"), want_item, got_item)
                {
                    return Some(diff);
                }
            }
            None
        }
        _ => (want != got).then(|| format!("{path}：fixture {want} ≠ 實際 {got}")),
    }
}

/// 比對單一案例，不一致時指出第一個不同的欄位。
fn compare_case(want: &Case, got: &Case) {
    let want_value = serde_json::to_value(want).expect("序列化 fixture 案例");
    let got_value = serde_json::to_value(got).expect("序列化實際案例");
    if let Some(diff) = first_difference(&format!("cases[{}]", got.id), &want_value, &got_value) {
        panic!(
            "keys fuzz golden 不一致：\n{diff}\n\n若這是刻意的行為變更，用 HT_BLESS=1 重新產生 fixture。"
        );
    }
}

/// 依 fixture 的順序逐案產生、比對。
fn run_compare() {
    if blessed() {
        return;
    }
    let Some(ctx) = context() else {
        return;
    };
    let golden = load_fixture();
    assert_eq!(
        golden.version, GOLDEN_VERSION,
        "keys fuzz golden 版號不符，請用 HT_BLESS=1 重新產生"
    );
    assert_eq!(
        golden.config,
        fixture_config(),
        "session 設定與 fixture 不同；確認刻意的話用 HT_BLESS=1 重新產生"
    );
    let cases = sequences();
    assert_eq!(
        golden.cases.len(),
        cases.len(),
        "fixture 案例數不符（預期 {}，實際 {}）；用 HT_BLESS=1 重新產生",
        cases.len(),
        golden.cases.len()
    );
    for (want, (id, shape, tokens)) in golden.cases.iter().zip(&cases) {
        assert_eq!(&want.id, id, "fixture 案例順序不符；用 HT_BLESS=1 重新產生");
        compare_case(want, &generate_case(&ctx, id, *shape, tokens));
    }
}

// ---------------------------------------------------------------------------
// 測試
// ---------------------------------------------------------------------------

/// `HT_BLESS=1` 時重新產生整份 fixture；平常跳過。
#[test]
fn test_bless_writes_fixture() {
    if !blessed() {
        return;
    }
    let Some(ctx) = context() else {
        return;
    };
    let golden = generate(&ctx);
    write_fixture(&golden);
}

/// 300 條隨機序列的完整比對。
///
/// 所有案例放在同一個 test，讓注音詞典與日文 pack 在自己的行程只解碼一次。
#[test]
fn test_keys_fuzz_golden_matches_fixture() {
    run_compare();
}
