//! 行為對照用的 replay 客戶端。
//!
//! 讀一份 script／語料，啟動 `jc-engine` 子行程，逐鍵送出，並把每個鍵之後的
//! 五個欄位印成一行 JSON：
//!
//! ```text
//! {"key":"w","preedit":"ㄊ","cursor":1,"segments":[[0,1,"japanese","latin"]]}
//! ```
//!
//! `cursor` 取協定的 `cursor_rune`（權威游標），不是只為相容保留、永遠指在
//! 字串結尾的 `cursor`；`segments` 的 `lang`／`style` 直接來自協定的
//! `mode`／`script`。
//!
//! `--script` 檔的一行是一個案例（`name | keys`）；檔中若沒有任何 `|`，整份
//! 檔就是一個名為 `script` 的案例。keys 以空白分隔，裸 token 的每個字元各送
//! 一個 `Key::char`，角括號 token 表示非字元鍵：
//!
//! ```text
//! <left> <right> <up> <down> <home> <end> <pgup> <pgdn>
//! <enter> <esc> <bs> <del> <tab> <shift-tab> <space>
//! <convert> <nonconvert> <f1>..<f24> <select:N> <idle> <commit>
//! <left-ratio:1/3> <left-ratio:1/2> <left-tail:1>
//! ```
//!
//! `<select:N>` 的 N 從 0 起算；`<idle>` 送 `Request::Idle`，`<commit>` 送
//! `Request::Commit`。`<idle>`／`<commit>` 不是按鍵，但一樣輸出狀態行，讓
//! 差異工具看得到停頓轉換與提交的結果。
//!
//! 位置 token 在執行時用左右鍵探測目前組字的 unit 邊界：`<left-ratio:A/B>`
//! 移到 `floor(U*A/B)` 個 unit 之後，`<left-tail:N>` 移到 `U-N`，U 是探測
//! 到的可見 unit 數。協定的 `segments` 是腳本分段，可能少於 unit，因此只在
//! 完全探測不到移動時當後備。位置 token 只輸出最後一行，不把內部探測的
//! 左右鍵混進逐鍵輸出。
//!
//! 多個案例共用同一個引擎行程；每個案例開始前送 `ResetPersonal`，清掉個人
//! 學習並重建空 session，讓案例互不影響。引擎路徑由 `JC_ENGINE_BIN` 決定，
//! 預設是同一個 target 目錄下的 `jc-engine`（`target/debug/examples/replay`
//! 對應 `target/debug/jc-engine`）。
//!
//! 這個程式只讀協定，不改引擎行為；`--neural off` 與暫存 personal 目錄讓
//! 同一份語料在兩顆執行檔上得到可比較的結果。

use std::env;
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};
use serde::Serialize;

/// 位置 token 的目標；實際 cursor 由執行時探測到的 unit 邊界決定。
enum Position {
    /// 目標 unit 索引 `floor(U * numerator / denominator)`。
    Ratio(u64, u64),
    /// 目標 unit 索引 `U - count`。
    Tail(u64),
}

/// 一個 script token 對應的協定動作。
enum Event {
    Key(Key, String),
    Select(usize, String),
    Idle(String),
    Commit(String),
    Position(Position, String),
}

impl Event {
    fn label(&self) -> &str {
        match self {
            Self::Key(_, label)
            | Self::Select(_, label)
            | Self::Idle(label)
            | Self::Commit(label)
            | Self::Position(_, label) => label,
        }
    }
}

/// 一個案例：名稱與依序送出的動作。
struct Case {
    name: String,
    events: Vec<Event>,
}

/// 輸出的一行；欄位順序固定，兩邊引擎的 replay 才能逐行直接比對。
#[derive(Serialize)]
struct KeyRecord {
    key: String,
    preedit: String,
    cursor: usize,
    segments: Vec<(usize, usize, String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    committed: Option<String>,
}

struct Args {
    data: PathBuf,
    mode: String,
    script: PathBuf,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut data = None;
        let mut mode = "mixed".to_string();
        let mut script = None;
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--data" => {
                    data = Some(PathBuf::from(args.next().context("--data 需要資料目錄")?));
                }
                "--mode" => {
                    mode = args.next().context("--mode 需要 mixed、zh 或 ja")?;
                }
                "--script" => {
                    script = Some(PathBuf::from(args.next().context("--script 需要檔案路徑")?));
                }
                "--help" | "-h" => {
                    print_usage();
                    std::process::exit(0);
                }
                other => bail!("未知參數 {other:?}；用 --help 看用法"),
            }
        }
        if !matches!(mode.as_str(), "mixed" | "zh" | "ja") {
            bail!("--mode 只接受 mixed、zh、ja，收到 {mode:?}");
        }
        Ok(Self {
            data: data.context("缺少 --data <dir>")?,
            mode,
            script: script.context("缺少 --script <file>")?,
        })
    }
}

fn print_usage() {
    println!(
        "replay --data <dir> --mode <mixed|zh|ja> --script <file>\n\
         \n\
         環境變數：JC_ENGINE_BIN 指定引擎執行檔；預設是同一個 target 目錄的 jc-engine。\n\
         JC_REPLAY_LIVE_OFF=1 時用 `ja_conversion: \"sentence\"`（逐字変換關閉）啟動。\n\
         JC_REPLAY_NEURAL=on 時把 `--neural` 開起來（預設 off）。"
    );
}

fn main() {
    if let Err(err) = run() {
        eprintln!("replay: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse()?;
    let cases = parse_script(&args.script)?;
    if cases.is_empty() {
        bail!("{} 沒有任何案例", args.script.display());
    }

    let temp = TempDir::new()?;
    let settings = temp.path().join("settings.json");
    let personal = temp.path().join("personal");
    fs::create_dir_all(&personal).context("建立暫存 personal 目錄")?;
    // live 關閉的對照：`JC_REPLAY_LIVE_OFF=1` 時先寫入 sentence 模式，
    // 兩顆引擎才會用同一份「逐字変換關閉」設定跑語料。
    if env::var("JC_REPLAY_LIVE_OFF").is_ok_and(|value| value == "1") {
        fs::write(
            &settings,
            r#"{"schema":2,"primary_language":"ja","ja_input_method":"romaji","ja_conversion":"sentence"}"#,
        )
        .context("寫入 live 關閉設定")?;
    }

    let mut engine = Engine::spawn(&args, &settings, &personal)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for case in &cases {
        // 每個案例都從乾淨的學習資料與空 session 開始。ResetPersonal 會重建
        // 這條連線目前的 session；之後不帶 id 的請求仍走 current。
        match engine.call(&Request::ResetPersonal)? {
            Response::Acknowledged { .. } => {}
            other => bail!("ResetPersonal 得到非預期回應：{other:?}"),
        }
        writeln!(out, "{}", serde_json::json!({ "case": case.name }))?;

        for event in &case.events {
            let record = engine.send(event)?;
            writeln!(out, "{}", serde_json::to_string(&record)?)?;
        }
    }

    writeln!(out, "{{\"done\":true}}")?;
    out.flush()?;
    engine.shutdown()?;
    Ok(())
}

/// 解析語料；有 `|` 的行是 `name | keys`，整份都沒有 `|` 時視為單一 script。
fn parse_script(path: &Path) -> Result<Vec<Case>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("讀取 script {}", path.display()))?;
    let mut lines = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines.push((number + 1, line.to_string()));
    }

    let named = lines.iter().any(|(_, line)| line.contains('|'));
    let mut cases = Vec::new();
    if named {
        for (number, line) in lines {
            let Some((name, keys)) = line.split_once('|') else {
                bail!("第 {number} 行缺少 '|'：{line:?}");
            };
            let name = name.trim();
            if name.is_empty() {
                bail!("第 {number} 行案例名稱為空");
            }
            cases.push(Case {
                name: name.to_string(),
                events: parse_events(keys, number)?,
            });
        }
        let mut seen = std::collections::BTreeSet::new();
        for case in &cases {
            if !seen.insert(case.name.clone()) {
                bail!("案例名稱重複：{:?}", case.name);
            }
        }
    } else {
        let mut events = Vec::new();
        for (number, line) in lines {
            events.extend(parse_events(&line, number)?);
        }
        cases.push(Case {
            name: "script".to_string(),
            events,
        });
    }
    if cases.iter().any(|case| case.events.is_empty()) {
        bail!("script 有空案例");
    }
    Ok(cases)
}

fn parse_events(keys: &str, line: usize) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    for token in keys.split_whitespace() {
        if token.starts_with('<') && token.ends_with('>') {
            events.push(parse_named(&token[1..token.len() - 1], line)?);
        } else {
            for ch in token.chars() {
                events.push(Event::Key(Key::char(ch, false), ch.to_string()));
            }
        }
    }
    Ok(events)
}

fn parse_named(name: &str, line: usize) -> Result<Event> {
    let lower = name.to_ascii_lowercase();
    let code = match lower.as_str() {
        "left" => Some(KeyCode::ArrowLeft),
        "right" => Some(KeyCode::ArrowRight),
        "up" => Some(KeyCode::Up),
        "down" => Some(KeyCode::Down),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pgup" | "pageup" => Some(KeyCode::PageUp),
        "pgdn" | "pagedown" => Some(KeyCode::PageDown),
        "tab" => Some(KeyCode::Tab),
        "shift-tab" | "shifttab" | "backtab" => Some(KeyCode::ShiftTab),
        "enter" | "return" => Some(KeyCode::Enter),
        "esc" | "escape" => Some(KeyCode::Escape),
        "bs" | "backspace" => Some(KeyCode::Backspace),
        "del" | "delete" => Some(KeyCode::Delete),
        "convert" => Some(KeyCode::Convert),
        "nonconvert" => Some(KeyCode::NonConvert),
        _ => None,
    };
    if let Some(code) = code {
        return Ok(Event::Key(
            Key::new(code, None, false),
            format!("<{lower}>"),
        ));
    }
    if lower == "space" {
        return Ok(Event::Key(Key::char(' ', false), "<space>".to_string()));
    }
    if lower == "idle" {
        return Ok(Event::Idle("<idle>".to_string()));
    }
    if lower == "commit" {
        return Ok(Event::Commit("<commit>".to_string()));
    }
    if let Some(rest) = lower.strip_prefix("select:") {
        let index: usize = rest
            .parse()
            .with_context(|| format!("第 {line} 行 <select:...> 索引不是整數：{name:?}"))?;
        return Ok(Event::Select(index, format!("<select:{index}>")));
    }
    if lower == "select" {
        return Ok(Event::Select(0, "<select:0>".to_string()));
    }
    if let Some(rest) = lower.strip_prefix("left-ratio:") {
        let (numerator, denominator) = rest
            .split_once('/')
            .with_context(|| format!("第 {line} 行 <left-ratio:...> 需要 A/B：{name:?}"))?;
        let numerator: u64 = numerator
            .parse()
            .with_context(|| format!("第 {line} 行 <left-ratio:...> 分子不是整數：{name:?}"))?;
        let denominator: u64 = denominator
            .parse()
            .with_context(|| format!("第 {line} 行 <left-ratio:...> 分母不是整數：{name:?}"))?;
        if denominator == 0 {
            bail!("第 {line} 行 <left-ratio:...> 分母不能是 0");
        }
        return Ok(Event::Position(
            Position::Ratio(numerator, denominator),
            format!("<left-ratio:{numerator}/{denominator}>"),
        ));
    }
    if let Some(rest) = lower.strip_prefix("left-tail:") {
        let count: u64 = rest
            .parse()
            .with_context(|| format!("第 {line} 行 <left-tail:...> 不是整數：{name:?}"))?;
        return Ok(Event::Position(
            Position::Tail(count),
            format!("<left-tail:{count}>"),
        ));
    }
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u8>() {
            if (1..=24).contains(&number) {
                return Ok(Event::Key(
                    Key::new(KeyCode::F(number), None, false),
                    format!("<f{number}>"),
                ));
            }
        }
    }
    bail!("第 {line} 行不認得的角括號 token：<{name}>")
}

struct StateView {
    preedit: String,
    cursor: usize,
    segments: Vec<jc_proto::SegmentInfo>,
}

impl StateView {
    fn from_response(response: Response) -> Result<Self> {
        match response {
            Response::State {
                preedit,
                cursor_rune,
                segments,
                ..
            } => Ok(Self {
                preedit,
                cursor: cursor_rune,
                segments,
            }),
            other => bail!("需要 State，得到 {other:?}"),
        }
    }
}

struct Engine {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Engine {
    fn spawn(args: &Args, settings: &Path, personal: &Path) -> Result<Self> {
        let binary = engine_binary();
        // 引擎的 warn 級 log（例如慢請求）會混進比對輸出；預設只留錯誤，
        // 需要除錯時用 JC_ENGINE_LOG=info 覆寫。
        let engine_log = env::var_os("JC_ENGINE_LOG").unwrap_or_else(|| "error".into());
        let neural = env::var("JC_REPLAY_NEURAL").unwrap_or_else(|_| "off".into());
        let mut child = Command::new(&binary)
            .env("RUST_LOG", engine_log)
            .arg("--data")
            .arg(&args.data)
            .arg("--mode")
            .arg(&args.mode)
            .arg("--neural")
            .arg(&neural)
            .arg("--settings")
            .arg(settings)
            .arg("--personal-dir")
            .arg(personal)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("啟動引擎 {}", binary.display()))?;
        let input = child.stdin.take().context("引擎沒有 stdin")?;
        let output = BufReader::new(child.stdout.take().context("引擎沒有 stdout")?);
        let mut engine = Self {
            child,
            input,
            output,
        };
        match engine.call(&Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "compose-harness-replay".to_string(),
        })? {
            Response::Ready { protocol, .. } if protocol == PROTOCOL_VERSION => {}
            other => bail!("握手失敗：{other:?}"),
        }
        Ok(engine)
    }

    fn call(&mut self, request: &Request) -> Result<Response> {
        write_message(&mut self.input, request, DEFAULT_MAX_FRAME).context("寫請求")?;
        read_message(&mut self.output, DEFAULT_MAX_FRAME)
            .context("讀回應")?
            .context("引擎在回應前結束")
    }

    /// 送出一個 script 動作；若引擎直接提交，補一次 Snapshot 取得提交後狀態。
    fn send(&mut self, event: &Event) -> Result<KeyRecord> {
        if let Event::Position(position, label) = event {
            let view = self.move_to_position(position)?;
            return Ok(record_from_view(label, view));
        }
        let request = match event {
            Event::Key(key, _) => Request::Key { key: *key },
            Event::Select(index, _) => Request::Select { index: *index },
            Event::Idle(_) => Request::Idle { session: 0 },
            Event::Commit(_) => Request::Commit,
            Event::Position(..) => unreachable!("Position 已在上面處理"),
        };
        let response = self.call(&request)?;
        let (record, committed) = match response {
            Response::State {
                preedit,
                cursor_rune,
                segments,
                ..
            } => (
                record_from_state(event.label(), preedit, cursor_rune, &segments),
                None,
            ),
            Response::Committed { text } => {
                let record = match self.call(&Request::Snapshot)? {
                    Response::State {
                        preedit,
                        cursor_rune,
                        segments,
                        ..
                    } => record_from_state(event.label(), preedit, cursor_rune, &segments),
                    other => bail!("Commit 後的 Snapshot 得到非預期回應：{other:?}"),
                };
                (record, Some(text))
            }
            // 少數路徑（例如越界 select）可能只回 Acknowledged；補一次 Snapshot。
            Response::Acknowledged { .. } => match self.call(&Request::Snapshot)? {
                Response::State {
                    preedit,
                    cursor_rune,
                    segments,
                    ..
                } => (
                    record_from_state(event.label(), preedit, cursor_rune, &segments),
                    None,
                ),
                other => bail!("Acknowledged 後的 Snapshot 得到非預期回應：{other:?}"),
            },
            Response::Error { code, message } => bail!("引擎回錯誤 {code:?}：{message}"),
            other => bail!("{} 得到非預期回應：{other:?}", event.label()),
        };
        Ok(KeyRecord {
            committed,
            ..record
        })
    }

    fn snapshot_view(&mut self) -> Result<StateView> {
        StateView::from_response(self.call(&Request::Snapshot)?)
    }

    fn press_view(&mut self, code: KeyCode) -> Result<StateView> {
        let key = Key::new(code, None, false);
        StateView::from_response(self.call(&Request::Key { key })?)
    }

    /// 把游標移到目前可見 unit 的指定比例／尾端位置。
    ///
    /// 協定的 `segments` 是腳本分段，不保證等於顯示 unit（例如 0.1.40 的
    /// `kyouhaiitenki` 只有 3 個 segment，實際有 5 個 unit）。因此先用左右鍵
    /// 走完整段組字，記錄游標停得住的每一個 unit 邊界，再依邊界數算目標；
    /// 完全探測不到移動時才退回 `segments` 數／preedit rune 數。
    fn move_to_position(&mut self, position: &Position) -> Result<StateView> {
        let start = self.snapshot_view()?;
        let mut cursor = start.cursor;
        let mut boundaries = vec![cursor];

        let mut stalled = 0;
        for _ in 0..64 {
            if cursor == 0 {
                break;
            }
            let view = self.press_view(KeyCode::ArrowLeft)?;
            if view.cursor == cursor {
                stalled += 1;
                if stalled >= 2 {
                    break;
                }
            } else {
                stalled = 0;
                cursor = view.cursor;
                boundaries.push(cursor);
            }
        }

        stalled = 0;
        for _ in 0..64 {
            let view = self.press_view(KeyCode::ArrowRight)?;
            if view.cursor == cursor {
                stalled += 1;
                if stalled >= 2 {
                    break;
                }
            } else {
                stalled = 0;
                cursor = view.cursor;
                boundaries.push(cursor);
            }
        }

        boundaries.sort_unstable();
        boundaries.dedup();
        let detected = boundaries.len().saturating_sub(1);
        let fallback = if start.segments.is_empty() {
            start.preedit.chars().count()
        } else {
            start.segments.len()
        };
        let units = if detected > 0 { detected } else { fallback };
        let mut index = match position {
            Position::Ratio(numerator, denominator) => {
                ((units as u128 * u128::from(*numerator)) / u128::from(*denominator)) as usize
            }
            Position::Tail(count) => units.saturating_sub(*count as usize),
        };
        if units > 0 {
            index = index.min(units - 1);
        } else {
            index = 0;
        }
        let target = boundaries.get(index).copied().unwrap_or(0);

        // 探測後游標在結尾；left 回目標 unit 的起點。
        stalled = 0;
        while cursor > target {
            let view = self.press_view(KeyCode::ArrowLeft)?;
            if view.cursor == cursor {
                stalled += 1;
                if stalled >= 2 {
                    break;
                }
            } else {
                stalled = 0;
                cursor = view.cursor;
            }
        }
        self.snapshot_view()
    }

    fn shutdown(mut self) -> Result<()> {
        // Shutdown 的回應是提交後的空快照；這裡只要求行程正常結束。
        let _ = self.call(&Request::Shutdown)?;
        let status = self.child.wait().context("等待引擎結束")?;
        if !status.success() {
            bail!("引擎結束碼 {status}");
        }
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn record_from_view(key: &str, view: StateView) -> KeyRecord {
    record_from_state(key, view.preedit, view.cursor, &view.segments)
}

fn record_from_state(
    key: &str,
    preedit: String,
    cursor: usize,
    segments: &[jc_proto::SegmentInfo],
) -> KeyRecord {
    KeyRecord {
        key: key.to_string(),
        preedit,
        cursor,
        segments: segments
            .iter()
            .map(|segment| {
                (
                    segment.start,
                    segment.end,
                    segment.mode.clone(),
                    segment.script.clone(),
                )
            })
            .collect(),
        committed: None,
    }
}

fn engine_binary() -> PathBuf {
    if let Some(path) = env::var_os("JC_ENGINE_BIN") {
        return PathBuf::from(path);
    }
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("replay"));
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let target = if dir.file_name().and_then(|name| name.to_str()) == Some("examples") {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    };
    target.join(format!("jc-engine{}", env::consts::EXE_SUFFIX))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = env::temp_dir().join(format!("jc-replay-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).with_context(|| format!("建立暫存目錄 {}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
