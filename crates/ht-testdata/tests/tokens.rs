//! 引擎令牌池的行為測試（`ht_testdata::token`）。
//!
//! - 同一個程序內兩個執行緒同時 acquire，不得拿到同一個 byte：同程序
//!   fcntl 對同一 byte 重複加鎖也會成功，靠模組內的 `Mutex`＋記錄擋住。
//! - 多個子行程同時 acquire，總持有數不得超過 `HT_TEST_TOKENS`：驗的是
//!   跨程序的 byte-range lock 真的互斥。
//!
//! 子行程用同一支測試執行檔的 `token_child_worker`（設 `HT_TOKEN_CHILD=1`
//! 才動作，平常是 no-op）。兩個測試都用 `HT_TEST_TOKEN_FILE` 指到自己的
//! 暫存鎖檔，不跟真的 `ht-engine` run 搶同一個池子。

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ht_testdata::token::acquire_engine_token;

fn unique_file(tag: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("系統時間")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "ht-test-tokens-{tag}-{}-{stamp}",
        std::process::id()
    ))
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("系統時間")
        .as_nanos()
}

#[test]
fn threads_in_same_process_get_distinct_bytes() {
    // 這個 binary 裡只有本測試會 acquire，所以在第一次 acquire 前設環境變數
    // 是安全的（`cargo test` 同 process 跑多測試時，也只有這裡會改）。
    std::env::set_var("HT_TEST_TOKENS", "2");
    std::env::set_var("HT_TEST_TOKEN_FILE", unique_file("threads"));

    let first = std::thread::spawn(acquire_engine_token);
    let second = std::thread::spawn(acquire_engine_token);
    let a = first.join().expect("第一個執行緒取得令牌");
    let b = second.join().expect("第二個執行緒取得令牌");

    assert!(
        a.byte() < 2 && b.byte() < 2,
        "byte 必須落在 0..2：{}、{}",
        a.byte(),
        b.byte()
    );
    assert_ne!(
        a.byte(),
        b.byte(),
        "同程序兩個執行緒拿到同一個 byte {}；程序內必須靠 Mutex＋記錄互斥",
        a.byte()
    );
}

/// 子行程用的 worker：`HT_TOKEN_CHILD=1` 時持有令牌 300ms 再釋放，並印出
/// 取得／釋放的時間；平常直接返回（在完整測試清單裡是 no-op）。
#[test]
fn token_child_worker() {
    if std::env::var_os("HT_TOKEN_CHILD").is_none() {
        return;
    }
    let token = acquire_engine_token();
    println!("TOKEN-CHILD backend={}", ht_testdata::token::backend_name());
    println!(
        "TOKEN-CHILD acquired pid={} byte={} ns={}",
        std::process::id(),
        token.byte(),
        now_ns()
    );
    std::thread::sleep(Duration::from_millis(300));
    let byte = token.byte();
    drop(token);
    // 解鎖之後才印釋放時間：重疊計算才不會把「已釋放、下一個剛接手」
    // 的那一瞬間算成三個。
    println!(
        "TOKEN-CHILD released pid={} byte={} ns={}",
        std::process::id(),
        byte,
        now_ns()
    );
}

#[derive(Debug)]
struct Event {
    pid: u32,
    byte: u64,
    ns: u128,
}

fn parse_events(stdout: &str, want: &str) -> Vec<Event> {
    let mut events = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("TOKEN-CHILD ") else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() != 4 || fields[0] != want {
            continue;
        }
        let field = |name: &str| {
            fields
                .iter()
                .find_map(|f| f.strip_prefix(&format!("{name}=")))
                .unwrap_or_else(|| panic!("{name} 欄位不見了：{line:?}"))
        };
        events.push(Event {
            pid: field("pid").parse().expect("pid"),
            byte: field("byte").parse().expect("byte"),
            ns: field("ns").parse().expect("ns"),
        });
    }
    events
}

#[test]
fn child_processes_never_exceed_token_count() {
    const TOKENS: usize = 2;
    const CHILDREN: usize = 4;

    let file = unique_file("children");
    let exe = std::env::current_exe().expect("自己的測試執行檔");
    let mut children: Vec<Child> = Vec::new();
    for _ in 0..CHILDREN {
        let child = Command::new(&exe)
            .args(["--exact", "token_child_worker", "--nocapture"])
            .env("HT_TOKEN_CHILD", "1")
            .env("HT_TEST_TOKENS", TOKENS.to_string())
            .env("HT_TEST_TOKEN_FILE", &file)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("啟動子行程");
        children.push(child);
    }

    // 等所有子行程結束（每個至少持有 300ms）；逾時視為卡死。
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut outputs = Vec::new();
    for mut child in children {
        loop {
            match child.try_wait().expect("等子行程") {
                Some(_) => break,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    panic!("子行程 60 秒內沒有結束：令牌可能沒被釋放");
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let output = child.wait_with_output().expect("讀子行程輸出");
        assert!(
            output.status.success(),
            "子行程失敗：{:?}",
            String::from_utf8_lossy(&output.stdout)
        );
        outputs.push(output);
    }

    let mut acquired = Vec::new();
    let mut released = Vec::new();
    let mut backends = Vec::new();
    for output in &outputs {
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("TOKEN-CHILD backend=") {
                backends.push(name.to_string());
            }
        }
        acquired.extend(parse_events(&text, "acquired"));
        released.extend(parse_events(&text, "released"));
    }
    eprintln!("令牌後端：{backends:?}；acquired={acquired:?}");

    assert_eq!(acquired.len(), CHILDREN, "每個子行程都要拿到令牌");
    assert_eq!(released.len(), CHILDREN, "每個子行程都要印釋放事件");
    for event in &acquired {
        assert!(
            event.byte < TOKENS as u64,
            "byte {} 超出 HT_TEST_TOKENS={TOKENS}",
            event.byte
        );
    }

    // 區間 [acquired, released) 的重疊峰值就是同時持有數。
    let mut peak = 0usize;
    for event in &acquired {
        let holders = acquired
            .iter()
            .filter(|other| {
                let end = released
                    .iter()
                    .find(|r| r.pid == other.pid)
                    .map(|r| r.ns)
                    .unwrap_or(u128::MAX);
                other.ns <= event.ns && event.ns < end
            })
            .count();
        peak = peak.max(holders);
    }
    eprintln!("同時持有令牌的 peak = {peak}（上限 HT_TEST_TOKENS={TOKENS}）");
    assert!(peak >= 1, "至少要有子行程拿到令牌");
    assert!(
        peak <= TOKENS,
        "同時持有令牌的 peak 是 {peak}，超過 HT_TEST_TOKENS={TOKENS}"
    );

    let _ = std::fs::remove_file(&file);
}
