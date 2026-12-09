//! I-6 regression：commit 之後的第二次 Backspace 不得再刪已送出的字。
//!
//! 實機症狀是 `妳 s <bs> <bs>`：`s` 被刪掉後第二次 Backspace 仍回
//! `handled=true`，外殼因此把已經 commit 的「妳」再刪一次。正確契約是
//! 第一次 Backspace 刪掉組字（handled=true），第二次組字已空、沒有可見
//! 變化，回 `handled=false` 讓應用程式自己處理。
//!
//! 全部走真正的 `jc-engine` 子行程（stdio 協定，TSF 外殼的等價路徑），
//! 不是只呼叫 `Session`。需要 `JC_TESTDATA`；資料不存在時跳過。

use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};
use jc_testdata::token::EngineToken;

mod support;

/// 這個 test binary 已 spawn 的引擎數；個人目錄命名用，避免同行程內撞名。
static SPAWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Engine {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。
    _token: EngineToken,
    /// 這次 spawn 的空白個人目錄；引擎結束後 best-effort 清掉。
    personal_dir: std::path::PathBuf,
}

impl Engine {
    fn spawn(root: &std::path::Path) -> Self {
        // 隔離學習狀態：引擎預設把 personal.json 寫在 $HOME（或
        // XDG_STATE_HOME）下，測試引擎若共用它，候選順序就會依賴這台
        // 機器的學習記錄——本機有「妳」的記錄時測試過、乾淨的 CI
        // runner 上統計首選是「你」，同一支測試兩邊結果不同。建一個
        // 空白暫存目錄傳 `--personal-dir`，與 `support::engine::EngineHandle`
        // 的隔離契約一致。
        let personal_dir = std::env::temp_dir().join(format!(
            "jc-backspace-boundary-personal-{}-{}",
            std::process::id(),
            SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&personal_dir);
        std::fs::create_dir_all(&personal_dir).expect("建立空白個人資料目錄");

        let mut command = Command::new(env!("CARGO_BIN_EXE_jc-engine"));
        command
            .arg("--data")
            .arg(root)
            .arg("--personal-dir")
            .arg(&personal_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, token) = support::engine::spawn_engine(&mut command);
        let input = child.stdin.take().expect("stdin");
        let output = BufReader::new(child.stdout.take().expect("stdout"));
        let mut engine = Self {
            child,
            input,
            output,
            _token: token,
            personal_dir,
        };
        let reply = engine.call(Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "backspace-commit-boundary".into(),
        });
        assert!(
            matches!(reply, Response::Ready { .. }),
            "握手失敗：{reply:?}"
        );
        engine
    }

    fn call(&mut self, request: Request) -> Response {
        write_message(&mut self.input, &request, DEFAULT_MAX_FRAME).expect("寫請求");
        self.input.flush().expect("flush 請求");
        read_message(&mut self.output, DEFAULT_MAX_FRAME)
            .expect("讀回應")
            .expect("應該有回應")
    }

    fn key_char(&mut self, ch: char) -> Response {
        self.call(Request::Key {
            key: Key::char(ch, false),
        })
    }

    fn press(&mut self, code: KeyCode) -> Response {
        self.call(Request::Key {
            key: Key::new(code, None, false),
        })
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            let reply = self.key_char(ch);
            assert!(
                matches!(reply, Response::State { .. }),
                "打 {ch:?} 應回 State，得到 {reply:?}"
            );
        }
    }

    fn shutdown(mut self) {
        let reply = self.call(Request::Shutdown);
        assert!(
            matches!(reply, Response::State { .. }),
            "Shutdown 應回 State，得到 {reply:?}"
        );
        drop(self.input);
        assert_eq!(
            self.child.wait().expect("等待引擎結束").code(),
            Some(0),
            "Shutdown 應以 0 結束"
        );
        // 引擎已結束，best-effort 清掉這次 spawn 的空白個人目錄。
        let _ = std::fs::remove_dir_all(&self.personal_dir);
    }
}

fn state_parts(response: &Response) -> (&str, Option<bool>, &str) {
    match response {
        Response::State {
            preedit,
            handled,
            committed,
            ..
        } => (preedit, *handled, committed),
        other => panic!("應該回 State，得到 {other:?}"),
    }
}

/// commit 的文字必須是 `expected`，且 post_state 的 committed 也是它。
fn expect_committed(response: &Response, expected: &str) {
    match response {
        Response::Committed { text, post_state } => {
            assert_eq!(text, expected, "commit 的文字必須是「{expected}」");
            if let Some(post) = post_state {
                let (preedit, handled, committed) = state_parts(post);
                assert_eq!(
                    committed, expected,
                    "post_state 要記住這次送出的「{expected}」"
                );
                assert_eq!(preedit, "", "commit 後不該留下組字");
                assert_eq!(handled, Some(true), "commit 的 post_state 應為 handled");
            }
        }
        other => panic!("commit 應回 Committed，得到 {other:?}"),
    }
}

/// `su3` 是「妳」的注音讀音（ㄋㄧˇ）。
fn type_you_reading(engine: &mut Engine) {
    engine.type_text("su3");
}

#[derive(Clone, Copy, Debug)]
enum CommitPath {
    /// `Select` 直接套用「妳」候選並 commit。
    Select,
    /// 無候選窗時按 Enter commit 目前組字。
    Enter,
    /// 開候選窗後選「妳」，再按 Enter commit。
    WindowEnter,
    /// `Literal` 放進「妳」後用 `Commit` 送出。
    LiteralCommit,
}

impl CommitPath {
    fn label(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Enter => "enter",
            Self::WindowEnter => "window-enter",
            Self::LiteralCommit => "literal-commit",
        }
    }
}

fn candidate_index(engine: &mut Engine, surface: &str) -> usize {
    match engine.call(Request::Snapshot) {
        Response::State { candidates, .. } => candidates
            .iter()
            .position(|text| text == surface)
            .unwrap_or_else(|| panic!("候選缺 {surface}：{candidates:?}")),
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

/// 目前組字的首選候選。Enter 會送出它；是哪個字取決於資料與學習狀態，
/// 斷言前先從引擎自己的快照讀出來，不寫死字元。
fn first_candidate(engine: &mut Engine) -> String {
    match engine.call(Request::Snapshot) {
        Response::State { candidates, .. } => candidates
            .first()
            .cloned()
            .unwrap_or_else(|| panic!("候選清單不應為空")),
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn commit_you(engine: &mut Engine, path: CommitPath) {
    match path {
        CommitPath::Select => {
            type_you_reading(engine);
            let index = candidate_index(engine, "妳");
            let reply = engine.call(Request::Select { index });
            expect_committed(&reply, "妳");
        }
        CommitPath::Enter => {
            type_you_reading(engine);
            // Enter 送出目前組字的首選；首選字元是資料＋學習狀態的函數
            // （空白學習狀態下 ㄋㄧˇ 的首選是「你」，有「妳」學習記錄時
            // 才是「妳」），斷言的是「commit 與快照首選一致」。
            let top = first_candidate(engine);
            let reply = engine.press(KeyCode::Enter);
            expect_committed(&reply, &top);
        }
        CommitPath::WindowEnter => {
            type_you_reading(engine);
            engine.press(KeyCode::Down);
            let index = candidate_index(engine, "妳");
            let applied = engine.call(Request::Select { index });
            let (preedit, handled, committed) = state_parts(&applied);
            assert_eq!(preedit, "妳", "開窗選候選後組字應是「妳」");
            assert_eq!(committed, "", "套用候選時還沒送出");
            assert_eq!(handled, Some(true), "套用候選是 handled");
            let reply = engine.press(KeyCode::Enter);
            expect_committed(&reply, "妳");
        }
        CommitPath::LiteralCommit => {
            let literal = engine.call(Request::Literal {
                text: "妳".into(),
                session: 0,
            });
            let (preedit, handled, committed) = state_parts(&literal);
            assert_eq!(preedit, "妳", "Literal 應把「妳」放進組字");
            assert_eq!(committed, "", "Literal 本身不送出");
            assert_eq!(handled, Some(true), "Literal 是 handled");
            let reply = engine.call(Request::Commit);
            expect_committed(&reply, "妳");
        }
    }
}

/// I-6 regression：四條 commit 路徑之後都必須是
/// `s` handled=true → bs1 handled=true → bs2 handled=false，且不重新送出文字。
#[test]
fn second_backspace_after_commit_is_not_handled() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut engine = Engine::spawn(&root);
    for path in [
        CommitPath::Select,
        CommitPath::Enter,
        CommitPath::WindowEnter,
        CommitPath::LiteralCommit,
    ] {
        commit_you(&mut engine, path);

        let s = engine.key_char('s');
        let (preedit, handled, committed) = state_parts(&s);
        assert_ne!(
            preedit,
            "",
            "{}：commit 後打 s 必須重新開始組字",
            path.label()
        );
        assert_eq!(handled, Some(true), "{}：s 應該被引擎吃掉", path.label());
        assert_eq!(committed, "", "{}：s 不該順便送出文字", path.label());

        let bs1 = engine.press(KeyCode::Backspace);
        let (preedit, handled, committed) = state_parts(&bs1);
        assert_eq!(preedit, "", "{}：第一次 Backspace 要刪掉組字", path.label());
        assert_eq!(
            handled,
            Some(true),
            "{}：刪掉組字最後一個字元仍是 handled",
            path.label()
        );
        assert_eq!(
            committed,
            "",
            "{}：第一次 Backspace 不送出文字",
            path.label()
        );

        let bs2 = engine.press(KeyCode::Backspace);
        let (preedit, handled, committed) = state_parts(&bs2);
        assert_eq!(
            preedit,
            "",
            "{}：第二次 Backspace 後仍不該有組字",
            path.label()
        );
        assert_eq!(
            handled,
            Some(false),
            "{}：組字已空時第二次 Backspace 必須交還應用程式（I-6）",
            path.label()
        );
        assert_eq!(
            committed,
            "",
            "{}：第二次 Backspace 不得重新送出或刪掉已 commit 的文字",
            path.label()
        );
    }
    engine.shutdown();
}

/// I-6 相鄰契約：候選窗開著時按 Backspace，`handled` 必須明確，
/// 且不能刪掉組字裡的字。
#[test]
fn backspace_with_candidate_window_open_keeps_text() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut engine = Engine::spawn(&root);
    type_you_reading(&mut engine);
    engine.press(KeyCode::Down);

    let before = engine.call(Request::Snapshot);
    let (preedit_before, _, _) = state_parts(&before);
    assert!(!preedit_before.is_empty(), "開窗後組字不該是空的");

    let bs = engine.press(KeyCode::Backspace);
    let (preedit_after, handled, committed) = state_parts(&bs);
    assert!(
        handled.is_some(),
        "候選窗開著時 Backspace 的 handled 不能是 None"
    );
    assert_eq!(
        preedit_after, preedit_before,
        "候選窗開著時 Backspace 不能刪掉組字"
    );
    assert_eq!(committed, "", "候選窗開著時 Backspace 不該送出文字");

    engine.shutdown();
}
