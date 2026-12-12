//! `replay` 子命令：走引擎實際路徑（`load_engine_data` → `Session::press`）
//! 重播 BopoMola 評測集，量使用者負擔指標。
//!
//! 與 `bench` 的差別：`bench` 把每個讀音丟給 stateless 的
//! [`crate::converter::ZhConverter`]，只看 `nbest` 的候選排名；這裡逐步按下
//! 讀音鍵，逐題讀 `Session::preedit()` 的第一名顯示，量「要選幾次字」與
//! 「省下多少按鍵」。
//!
//! 指標定義（可稽核；與 `scripts/eval/README.md` 的說明一致）：
//!
//! * `gold_len`：正解的字數，先去掉標點（`，。？！：、；` 與對應 ASCII）。
//!   分母與 BopoMola 的「每百字」一致，不把標點算進字數。
//! * `picks`：第一名顯示與正解在同一位置不同的字數（逐字比，短的一邊視為
//!   缺字），`--exact` 時用精確比對、否則用寬鬆對照；判準下算對的列是 0。
//!   每一個不同的字算一次「選字」（1 鍵）；這是一條可稽核的上界：一個詞級
//!   候選一次修好兩個字時仍記 2 次，方向鍵與翻頁不計（見 README 的限制）。
//! * `keystrokes`：讀完整句的注音按鍵＋`picks` 次選字鍵。Enter 不計，
//!   因為基準與實際兩邊都有。
//! * `kyss`（keystroke savings）：`1 − Σkeystrokes ÷ Σ(reading_keys + gold_len)`。
//!   分母是「逐字選第一個候選」的基準：每個字打完整讀音＋一次選字鍵。
//! * `top1_ok`：第一名顯示（`preedit`）在判準下等於正解。
//! * `oov`：第一名不是正解，而且正解不在最後一次的候選清單（深度
//!   `--top`，預設 32）裡；等於 BopoMola 的「oracle@N 沒找到」。
//! * `picks_per100`：`Σpicks ÷ Σgold_len × 100`。
//!
//! 重用 session：每題後 `Session::reset()`（只清組字，不送出、不寫學習），
//! 因此 `committed` 恆為空；`--no-reuse` 每題重開一個 `Session` 供對照。
//! `reuse_matches_reopen` 單元測試抽 10 題逐欄比對。

use std::io::Write;
use std::path::PathBuf;

use ht_core::key::Key;
use ht_core::session::Session;
use ht_core::Mode;

use crate::bopomola_cmd::{load_rows, resolve_root, resolve_variants_path, Judge, SETS};
use crate::cli::CliError;
use crate::data;

/// `replay` 子命令的參數。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayOptions {
    /// 評測集根目錄；未指定時用 repo 的 `testdata/eval/bopomola`。
    pub root: Option<PathBuf>,
    /// 引擎資料根目錄（含 `build-zh/` 與 `build-zh-bigram/`）；預設由 testdata 推導。
    pub data_root: Option<PathBuf>,
    /// 覆寫 bigram 語言模型；對照舊 lm 時用。
    pub lm: Option<PathBuf>,
    /// 候選深度；同時是 OOV 的 oracle@N。
    pub top: usize,
    /// 輸出 JSON 而非表格。
    pub json: bool,
    /// 逐題明細（TSV）輸出路徑。
    pub per_case: Option<PathBuf>,
    /// 逐列統計（`列號\t對錯\t錯字數\t正解字數`）輸出路徑。
    pub rowstats: Option<PathBuf>,
    /// 精確比對；預設寬鬆對照。
    pub exact: bool,
    /// 重用同一個 session（預設）；`false` 每題重開。
    pub reuse: bool,
    /// 啟用 zh-select 神經重排；預設關閉，維持可重現。
    pub select_model: bool,
}

/// 一題的重播結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaseOutcome {
    /// 選字次數（不同的字數）。
    pub picks: usize,
    /// 讀音按鍵＋選字鍵。
    pub keystrokes: usize,
    /// 正解字數（不含標點）。
    pub gold_len: usize,
    /// 第一名顯示是否符合正解。
    pub top1_ok: bool,
    /// 正解是否不在候選清單（oracle@N 沒找到）。
    pub oov: bool,
    /// 第一名顯示（給 rowstats 用）。
    pub display: String,
}

/// 一題的逐題明細。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseRecord {
    set: String,
    id: String,
    picks: usize,
    keystrokes: usize,
    gold_len: usize,
    top1_ok: bool,
    oov: bool,
}

/// 一個集合（或總計）的加總。
#[derive(Debug, Clone, Default, PartialEq)]
struct Stats {
    n: u64,
    picks: u64,
    keystrokes: u64,
    reading_keys: u64,
    gold_len: u64,
    top1: u64,
    oov: u64,
    errors: u64,
    errors_gold_len: u64,
}

impl Stats {
    /// 把一題的結果累加進來。
    fn add(&mut self, outcome: &CaseOutcome, errors: u64, errors_gold_len: u64) {
        self.n += 1;
        self.picks += outcome.picks as u64;
        self.keystrokes += outcome.keystrokes as u64;
        self.reading_keys += (outcome.keystrokes - outcome.picks) as u64;
        self.gold_len += outcome.gold_len as u64;
        self.top1 += u64::from(outcome.top1_ok);
        self.oov += u64::from(outcome.oov);
        self.errors += errors;
        self.errors_gold_len += errors_gold_len;
    }

    /// 每百字選字次數；分母 0 回傳 0。
    fn picks_per100(&self) -> f64 {
        if self.gold_len == 0 {
            0.0
        } else {
            self.picks as f64 / self.gold_len as f64 * 100.0
        }
    }

    /// 省鍵比例；分母 0 回傳 0。
    fn kyss(&self) -> f64 {
        keystroke_savings(
            self.reading_keys as usize,
            self.picks as usize,
            self.gold_len as usize,
        )
    }

    /// top-1 比率。
    fn top1_rate(&self) -> f64 {
        ratio(self.top1, self.n)
    }

    /// OOV 比率。
    fn oov_rate(&self) -> f64 {
        ratio(self.oov, self.n)
    }

    /// 字元錯誤率（Σ錯字數 ÷ Σ正解字數，用 rowstats 的全字數）。
    fn cer(&self) -> f64 {
        ratio(self.errors, self.errors_gold_len)
    }
}

/// 比例；分母 0 回傳 0。
fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// 是不是「每百字」不計的標點。
fn is_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。' | '？' | '！' | '：' | '、' | '；' | ',' | '.' | '?' | '!' | ':' | ';'
    )
}

/// 去掉標點，給 picks 與 gold_len 用（BopoMola 的分母不計標點）。
fn without_punct(text: &str) -> String {
    text.chars().filter(|ch| !is_punct(*ch)).collect()
}

/// 逐字比較第一名顯示與正解，回傳不同位置數。
///
/// 短的一邊缺字也算不同；判準下算對的列由呼叫端直接給 0。
pub(crate) fn positional_picks(display: &str, gold: &str) -> usize {
    let shown: Vec<char> = without_punct(display).chars().collect();
    let want: Vec<char> = without_punct(gold).chars().collect();
    let len = shown.len().max(want.len());
    (0..len)
        .filter(|&index| shown.get(index) != want.get(index))
        .count()
}

/// 省鍵比例：`1 − (reading_keys + picks) / (reading_keys + gold_len)`。
pub(crate) fn keystroke_savings(reading_keys: usize, picks: usize, gold_len: usize) -> f64 {
    let actual = reading_keys + picks;
    let baseline = reading_keys + gold_len;
    if baseline == 0 {
        0.0
    } else {
        1.0 - actual as f64 / baseline as f64
    }
}

/// 打完整句讀音，回傳按鍵數。
fn type_reading(session: &mut Session, reading: &str) -> Result<usize, String> {
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    let mut keys = 0usize;
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let pressed = keyboard
            .keys(&syllable)
            .map_err(|err| format!("音節 {} 沒有按鍵：{err}", syllable.as_str()))?;
        for ch in pressed.chars() {
            session.press(Key::char(ch, false));
            keys += 1;
        }
    }
    Ok(keys)
}

/// 重播一題：打完整句讀音，讀第一名顯示並算指標。
pub(crate) fn play(
    session: &mut Session,
    reading: &str,
    gold: &str,
    judge: &Judge<'_>,
) -> Result<CaseOutcome, String> {
    let reading_keys = type_reading(session, reading)?;
    let display = session.preedit();
    let want = judge.want(gold, reading);
    let top1_ok = judge.matches(&display, &want, reading);
    let picks = if top1_ok {
        0
    } else {
        positional_picks(&display, gold)
    };
    let gold_len = without_punct(gold).chars().count();
    let oov = !top1_ok
        && !session
            .candidates()
            .iter()
            .any(|candidate| judge.matches(&candidate.surface, &want, reading));
    Ok(CaseOutcome {
        picks,
        keystrokes: reading_keys + picks,
        gold_len,
        top1_ok,
        oov,
        display,
    })
}

/// 跑完所有集合，輸出總表（或 JSON）與逐題明細。
pub fn run(options: &ReplayOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let root = resolve_root(&options.root)?;
    let testdata = data::testdata_dir(None)?;
    let data_root = options
        .data_root
        .clone()
        .unwrap_or_else(|| data::data_root(&testdata));

    // 日文神經模型與注音 replay 無關；沒指定時關掉，避免多載一份模型。
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }
    let mut engine = ht_engine::loader::load_engine_data(&data_root).map_err(|err| {
        CliError::data(format!(
            "載入引擎資料失敗（{}）：{err}",
            data_root.display()
        ))
    })?;
    if let Some(path) = &options.lm {
        // 詞典的 unigram 成本在載入時就攤進 LexEntry；只換 `zh.lm` 會留下
        // 原本 LM 的 unigram 成本，對照就失真。整份注音資源用舊 lm 重載，
        // 與 stateless `convert --lm` 的語意一致；Session 路徑不變。
        let zh_dir = data_root.join(ht_engine::loader::ZH_DIR);
        engine.zh = ht_engine::loader::load_zh_bin_resources_with_lm(&zh_dir, Some(path)).map_err(
            |err| {
                CliError::data(format!(
                    "用 lm {} 重建注音資源失敗（{}）：{err}",
                    path.display(),
                    zh_dir.display()
                ))
            },
        )?;
    }
    if !options.select_model {
        data::disable_select_model();
    }

    let mut config = engine.session_config(Mode::Mixed);
    config.max_candidates = options.top.max(1);
    // 評測不寫學習；沒有 PersonalStore 時本來就不影響排序，這裡明確關掉。
    config.learning = false;

    let lenient = if options.exact {
        None
    } else {
        let path = resolve_variants_path(std::env::var_os("HT_VARIANTS"))?;
        let table = ht_eval::Lenient::load(&path)
            .map_err(|err| CliError::eval(format!("載入寬鬆對照表失敗：{err}")))?;
        Some((path, table))
    };
    let judge = match &lenient {
        Some((_, table)) => Judge::Lenient(table),
        None => Judge::Exact,
    };
    let judge_label = match &lenient {
        Some((path, table)) => format!(
            "寬鬆對照（{}，{} 組異體對；HT_VARIANTS 可覆寫）",
            path.display(),
            table.len()
        ),
        None => "精確比對（--exact）".to_string(),
    };

    let mut session = Session::new(config.clone());
    let mut results: Vec<(String, Stats)> = Vec::new();
    let mut total = Stats::default();
    let mut records: Vec<CaseRecord> = Vec::new();
    let mut rowstats: Vec<(bool, String, String)> = Vec::new();

    for spec in SETS {
        let Some(loaded) = load_rows(&root, spec)? else {
            continue;
        };
        let mut stats = Stats::default();
        for row in &loaded.rows {
            let Some(reading) = row.reading.as_deref() else {
                continue;
            };
            if options.reuse {
                session.reset();
            } else {
                session = Session::new(config.clone());
            }
            let outcome = play(&mut session, reading, &row.sentence, &judge)
                .map_err(|err| CliError::eval(format!("重播 {} 失敗：{err}", row.id)))?;
            let (errors, errors_gold_len) =
                ht_eval::row_stats(&outcome.display, &row.sentence, outcome.top1_ok);
            stats.add(&outcome, u64::from(errors), u64::from(errors_gold_len));
            total.add(&outcome, u64::from(errors), u64::from(errors_gold_len));
            records.push(CaseRecord {
                set: spec.name.to_string(),
                id: row.id.clone(),
                picks: outcome.picks,
                keystrokes: outcome.keystrokes,
                gold_len: outcome.gold_len,
                top1_ok: outcome.top1_ok,
                oov: outcome.oov,
            });
            rowstats.push((
                outcome.top1_ok,
                outcome.display.clone(),
                row.sentence.clone(),
            ));
        }
        results.push((spec.name.to_string(), stats));
    }

    if let Some(path) = &options.rowstats {
        std::fs::write(path, ht_eval::format_rowstats(&rowstats))
            .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    }
    if let Some(path) = &options.per_case {
        write_per_case(path, &records)?;
    }

    let source = match &options.lm {
        Some(path) => format!("{}（lm 覆寫：{}）", data_root.display(), path.display()),
        None => format!("{}（build-zh＋bigram LM）", data_root.display()),
    };
    if options.json {
        write_json(&results, &total, &source, &judge_label, options, out)?;
    } else {
        write_table(&results, &total, &source, &judge_label, options, out)?;
    }
    Ok(())
}

/// 寫逐題明細 TSV。
///
/// 欄位固定：`set id picks keystrokes gold_len top1_ok oov`；沒有句子或讀音內容。
fn write_per_case(path: &std::path::Path, records: &[CaseRecord]) -> Result<(), CliError> {
    let mut text = String::from("set\tid\tpicks\tkeystrokes\tgold_len\ttop1_ok\toov\n");
    for record in records {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            record.set,
            record.id,
            record.picks,
            record.keystrokes,
            record.gold_len,
            u8::from(record.top1_ok),
            u8::from(record.oov),
        ));
    }
    std::fs::write(path, text)
        .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    Ok(())
}

/// 表格輸出。
fn write_table(
    results: &[(String, Stats)],
    total: &Stats,
    source: &str,
    judge: &str,
    options: &ReplayOptions,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    writeln!(
        out,
        "BopoMola 使用者負擔（引擎路徑：load_engine_data → Session::press）"
    )?;
    writeln!(out, "引擎資料：{source}")?;
    writeln!(out, "判準：{judge}")?;
    writeln!(
        out,
        "定義：picks＝第一名顯示與正解不同的字數（每字 1 次選字）；picks/100＝Σpicks÷Σ正解字數×100；\
         kyss＝1−Σ(讀音鍵＋選字鍵)÷Σ(讀音鍵＋正解字數)；OOV＝正解不在前 {top} 名候選；\
         CER＝Σ錯字數÷Σ正解字數；候選深度 {top}；session {}",
        if options.reuse { "重用" } else { "每題重開" },
        top = options.top,
    )?;
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>9} {:>8} {:>7} {:>7} {:>7}",
        "集合", "n", "picks/100", "kyss", "top1", "OOV", "CER"
    )?;
    for (name, stats) in results {
        write_row(out, name, stats)?;
    }
    write_row(out, "總計", total)?;
    Ok(())
}

fn write_row(out: &mut dyn Write, name: &str, stats: &Stats) -> Result<(), CliError> {
    writeln!(
        out,
        "{:<22} {:>4} {:>9.2} {:>8.4} {:>6.1}% {:>6.1}% {:>6.2}%",
        name,
        stats.n,
        stats.picks_per100(),
        stats.kyss(),
        stats.top1_rate() * 100.0,
        stats.oov_rate() * 100.0,
        stats.cer() * 100.0,
    )?;
    Ok(())
}

/// JSON 輸出；欄位順序固定，方便 diff。
fn write_json(
    results: &[(String, Stats)],
    total: &Stats,
    source: &str,
    judge: &str,
    options: &ReplayOptions,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let block = |name: &str, stats: &Stats| {
        serde_json::json!({
            "name": name,
            "n": stats.n,
            "picks": stats.picks,
            "keystrokes": stats.keystrokes,
            "reading_keys": stats.reading_keys,
            "gold_len": stats.gold_len,
            "picks_per100": stats.picks_per100(),
            "kyss": stats.kyss(),
            "top1": stats.top1,
            "top1_rate": stats.top1_rate(),
            "oov": stats.oov,
            "oov_rate": stats.oov_rate(),
            "errors": stats.errors,
            "cer": stats.cer(),
        })
    };
    let value = serde_json::json!({
        "source": source,
        "judge": judge,
        "top": options.top,
        "reuse": options.reuse,
        "select_model": options.select_model,
        "sets": results
            .iter()
            .map(|(name, stats)| block(name, stats))
            .collect::<Vec<_>>(),
        "total": block("total", total),
    });
    let text = serde_json::to_string_pretty(&value)
        .map_err(|err| CliError::eval(format!("輸出 JSON 失敗：{err}")))?;
    writeln!(out, "{text}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_are_hand_counted_positional_mismatches() {
        assert_eq!(positional_picks("我愛你", "我愛你"), 0);
        assert_eq!(positional_picks("我艾你", "我愛你"), 1);
        assert_eq!(positional_picks("我愛", "我愛你"), 1, "缺字算一次");
        assert_eq!(positional_picks("我愛你你", "我愛你"), 1, "多字算一次");
        assert_eq!(positional_picks("", "我愛你"), 3);
        // 標點不進分母，也不進 comparison。
        assert_eq!(positional_picks("我愛你，", "我愛你。"), 0);
        assert_eq!(positional_picks("我愛你", "我愛你。"), 0);
    }

    #[test]
    fn stats_aggregate_picks_per100_and_kyss() {
        // 兩題：第一題 10 個讀音鍵、2 次選字、5 字；第二題 8 個讀音鍵、
        // 0 次選字、4 字。picks/100 = 2/9×100；kyss = 1−20/27。
        let mut stats = Stats::default();
        stats.add(
            &CaseOutcome {
                picks: 2,
                keystrokes: 12,
                gold_len: 5,
                top1_ok: false,
                oov: false,
                display: String::new(),
            },
            2,
            5,
        );
        stats.add(
            &CaseOutcome {
                picks: 0,
                keystrokes: 8,
                gold_len: 4,
                top1_ok: true,
                oov: false,
                display: String::new(),
            },
            0,
            4,
        );
        assert_eq!(stats.picks, 2);
        assert_eq!(stats.reading_keys, 18);
        assert!((stats.picks_per100() - (2.0 / 9.0 * 100.0)).abs() < 1e-12);
        assert!((stats.kyss() - (1.0 - 20.0 / 27.0)).abs() < 1e-12);
        assert!((stats.top1_rate() - 0.5).abs() < 1e-12);
        assert!((stats.cer() - (2.0 / 9.0)).abs() < 1e-12);
    }

    #[test]
    fn kyss_matches_a_hand_calculation() {
        // 10 個讀音鍵、2 次選字、正解 5 字：
        // 實際 12 鍵、逐字基準 15 鍵，省下 3/15 = 0.2。
        assert!((keystroke_savings(10, 2, 5) - 0.2).abs() < 1e-12);
        // 沒有選字時省下每個字一次選字鍵。
        assert!((keystroke_savings(10, 0, 5) - (5.0 / 15.0)).abs() < 1e-12);
        // 選字比字數多時可以為負（例如補字）。
        assert!(keystroke_savings(10, 8, 5) < 0.0);
        assert_eq!(keystroke_savings(0, 0, 0), 0.0);
    }

    /// 重用 `Session::reset()` 與每題重開的結果要逐欄相同。
    ///
    /// 抽 `dev/user-typing.txt` 前 10 題；缺資料時跳過（與其他資料相依測試一致）。
    #[test]
    fn reuse_matches_reopen() {
        let Some(root) = ht_testdata::root() else {
            ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
            return;
        };
        if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
            std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
        }
        let engine = match ht_engine::loader::load_engine_data(&root) {
            Ok(engine) => engine,
            Err(err) => {
                ht_testdata::report_missing(&format!("載入引擎資料失敗：{err}"));
                return;
            }
        };
        crate::data::disable_select_model();
        let mut config = engine.session_config(Mode::Mixed);
        config.max_candidates = 32;
        config.learning = false;

        let path = ht_testdata::repo_testdata()
            .join("eval")
            .join("bopomola")
            .join("dev")
            .join("user-typing.txt");
        let rows = ht_eval::load_pipe(&path, "dev/user-typing").expect("讀取題庫");
        let judge = Judge::Exact;

        let mut reused = Session::new(config.clone());
        let cases: Vec<_> = rows
            .iter()
            .filter(|row| row.reading.is_some())
            .take(10)
            .collect();
        assert_eq!(cases.len(), 10, "題庫應有至少 10 題有讀音");
        for row in cases {
            reused.reset();
            let a = play(
                &mut reused,
                row.reading.as_deref().unwrap(),
                &row.sentence,
                &judge,
            )
            .expect("重用 session 重播");
            let mut fresh = Session::new(config.clone());
            let b = play(
                &mut fresh,
                row.reading.as_deref().unwrap(),
                &row.sentence,
                &judge,
            )
            .expect("重開 session 重播");
            assert_eq!(a, b, "{} 重用與重開結果不同", row.id);
        }
    }
}
