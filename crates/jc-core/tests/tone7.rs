//! 真實注音資料的回歸測試：輕聲按鍵延遲與字元邊界 panic。
//!
//! 資料包不在時整組跳過；`JC_TESTDATA` 可覆寫資料根目錄。
//!
//! 延遲預算量的是**執行緒 CPU time**，不是 wall-clock。全量 nextest 會讓
//! 多個重測試同時排隊，wall-clock 會被排程與其他測試拉長，CPU time 才反映
//! 這次按鍵真正花掉多少計算。失敗訊息同時印出兩者，方便分辨「真的算太久」
//! 與「只是被排隊」。

use std::sync::Arc;
use std::time::{Duration, Instant};

use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::score::{probability_cost, BigramLm, ScoreContext, ZhLm};
use jc_core::session::{Session, SessionConfig};
use jc_core::{Key, Mode};

/// 一次按鍵允許的最長 CPU 時間；超過就是使用者感受到的卡鍵。
const KEY_BUDGET: Duration = Duration::from_millis(50);

/// 量目前執行緒的 CPU time。
///
/// Linux／macOS 用 `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`；Windows 用
/// `GetThreadTimes` 加總 kernel 與 user time。其他平台退回 wall-clock，
/// 只求能編譯，實際 CI 與開發平台都在前三者。
#[cfg(unix)]
mod cpu_time {
    use std::time::Duration;

    pub struct Start(libc::timespec);

    fn read() -> libc::timespec {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` 是有效的 timespec，clock id 是常數。
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        assert_eq!(
            rc,
            0,
            "clock_gettime(CLOCK_THREAD_CPUTIME_ID) 失敗：{}",
            std::io::Error::last_os_error()
        );
        ts
    }

    pub fn now() -> Start {
        Start(read())
    }

    pub fn elapsed(start: &Start) -> Duration {
        let end = read();
        let secs = end.tv_sec - start.0.tv_sec;
        let nanos = end.tv_nsec - start.0.tv_nsec;
        if nanos < 0 {
            Duration::new((secs - 1) as u64, (nanos + 1_000_000_000) as u32)
        } else {
            Duration::new(secs as u64, nanos as u32)
        }
    }
}

#[cfg(windows)]
mod cpu_time {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    pub struct Start {
        kernel: u64,
        user: u64,
    }

    fn ticks(ft: &FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
    }

    fn read() -> (u64, u64) {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        // SAFETY: 四個 FILETIME 都是有效可寫的區域；GetCurrentThread 回傳的
        // pseudo handle 不需要關閉。
        let ok = unsafe {
            GetThreadTimes(
                GetCurrentThread(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        assert_ne!(
            ok,
            0,
            "GetThreadTimes 失敗：{}",
            std::io::Error::last_os_error()
        );
        (ticks(&kernel), ticks(&user))
    }

    pub fn now() -> Start {
        let (kernel, user) = read();
        Start { kernel, user }
    }

    pub fn elapsed(start: &Start) -> Duration {
        let (kernel, user) = read();
        // FILETIME 的單位是 100ns。
        let delta = (kernel + user).saturating_sub(start.kernel + start.user);
        Duration::from_nanos(delta * 100)
    }
}

#[cfg(not(any(unix, windows)))]
mod cpu_time {
    use std::time::{Duration, Instant};

    pub struct Start(Instant);

    pub fn now() -> Start {
        Start(Instant::now())
    }

    pub fn elapsed(start: &Start) -> Duration {
        start.0.elapsed()
    }
}

fn real_session(mode: Mode) -> Option<Session> {
    real_session_with_lm(mode, true)
}

fn real_session_with_lm(mode: Mode, with_lm: bool) -> Option<Session> {
    let root = jc_testdata::root()?;
    // 出貨版面：詞典在 build-zh/、bigram 在 build-zh-bigram/。
    if !root.join("build-zh-bigram/manifest.json").is_file() {
        return None;
    }
    let bundle =
        jc_data::zh::Bundle::open_split(root.join("build-zh"), root.join("build-zh-bigram"))
            .expect("shipped 注音資料包要能載入");
    let lm = ZhLm::from_lm(bundle.lm);
    let mut lexicon = InMemoryLexicon::new();
    for view in bundle.lexicon.entries() {
        let unigram = lm.uni(view.surface);
        let cost = probability_cost(view.prw as f64).saturating_add(probability_cost(unigram));
        lexicon.push(LexEntry::new(
            view.surface,
            bundle.lexicon.reading(view.index),
            cost,
            0,
        ));
    }
    let mut config = SessionConfig::new(mode);
    config.zh_lexicon = Some(Arc::new(lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    if with_lm {
        config.zh_lm = Some(Arc::new(lm));
    }
    Some(Session::new(config))
}

fn press(session: &mut Session, keys: &str) -> String {
    let mut preedit = String::new();
    for ch in keys.chars() {
        preedit = session.press(Key::char(ch, false)).preedit;
    }
    preedit
}

#[test]
fn tone7_key_stays_within_budget() {
    let Some(mut session) = real_session(Mode::Mixed) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過延遲測試");
        return;
    };
    let mut preedit = String::new();
    for ch in "gp6au42k7".chars() {
        let wall = Instant::now();
        let cpu = cpu_time::now();
        preedit = session.press(Key::char(ch, false)).preedit;
        let cpu_elapsed = cpu_time::elapsed(&cpu);
        let wall_elapsed = wall.elapsed();
        assert!(
            cpu_elapsed < KEY_BUDGET,
            "按鍵 {ch:?} CPU time {cpu_elapsed:?}，超過 {KEY_BUDGET:?}（wall-clock {wall_elapsed:?}）；目前 preedit={preedit:?}"
        );
    }
    assert_eq!(preedit, "神秘的");
}

#[test]
fn tone7_without_bigram_stays_within_budget() {
    let Some(mut session) = real_session_with_lm(Mode::Mixed, false) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過無 bigram 延遲測試");
        return;
    };
    let mut preedit = String::new();
    for ch in "gp6au42k7".chars() {
        let wall = Instant::now();
        let cpu = cpu_time::now();
        preedit = session.press(Key::char(ch, false)).preedit;
        let cpu_elapsed = cpu_time::elapsed(&cpu);
        let wall_elapsed = wall.elapsed();
        assert!(
            cpu_elapsed < KEY_BUDGET,
            "無 bigram 時按鍵 {ch:?} CPU time {cpu_elapsed:?}，超過 {KEY_BUDGET:?}（wall-clock {wall_elapsed:?}）；目前 preedit={preedit:?}"
        );
    }
    assert_eq!(preedit, "神秘的");
}

#[test]
fn tone7_fourth_syllable_never_reverts_both_characters() {
    let Some(mut session) = real_session(Mode::Mixed) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過重算測試");
        return;
    };
    press(&mut session, "gp6au42k");
    let snapshot = session.press(Key::char('4', false));
    assert!(
        snapshot.preedit.starts_with("神秘"),
        "第四鍵不得把前兩個字同時退回原始注音：{:?}",
        snapshot.preedit
    );
}

#[test]
fn tone7_then_au4_does_not_panic() {
    let Some(mut session) = real_session(Mode::Mixed) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過 panic 回歸測試");
        return;
    };
    let preedit = press(&mut session, "gp6au42k7au4");
    assert!(
        preedit.starts_with("神秘"),
        "續打ㄇㄧ後仍應保留已轉換的字：{preedit:?}"
    );
}

/// 這個分支從 v0.1.21 開出，還沒有 `fix-early-zh-convert` 的多音節規則；
/// 從 v0.1.22 起，同一個 run 裡未完成的 `ㄨㄢ` 才不會提早轉字。
///
/// `j0w96` 是行為探針：有規則時停在 `ㄨㄢ台`，沒有時已經變成 `灣台`。
/// 探針只選期望值，實際輸出仍逐字比對。
fn keeps_unfinished_zhuyin() -> bool {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
    lex.push(LexEntry::new("灣", "ㄨㄢ", 0, 0));
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    let mut session = Session::new(config);
    press(&mut session, "j0w96") == "ㄨㄢ台"
}

#[test]
fn existing_zh_sequences_stay_stable() {
    fn assert_sequence(keys: &str, expected: &str) {
        let Some(mut session) = real_session(Mode::Mixed) else {
            jc_testdata::report_missing("缺少 build-zh-bigram，跳過既有序列測試");
            return;
        };
        assert_eq!(press(&mut session, keys), expected, "序列 {keys:?}");
    }

    assert_sequence("au42k7", "密的");
    assert_sequence("w96j0", "台ㄨㄢ");
    if keeps_unfinished_zhuyin() {
        assert_sequence("w96j0w96j0", "台ㄨㄢ台ㄨㄢ");
        assert_sequence("w96j0w96j0 ", "台ㄨㄢ台灣");
    } else {
        // v0.1.21 基底：同一個 run 的未完成音節仍會提早轉字。
        assert_sequence("w96j0w96j0", "台灣台灣");
        assert_sequence("w96j0w96j0 ", "台灣台灣");
    }
}
