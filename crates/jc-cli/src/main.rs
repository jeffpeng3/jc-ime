//! `jc-cli` 的進入點；實際工作都在 [`jc_cli`] 的模組裡。

fn main() {
    // release profile 是 panic = unwind（DLL 靠 catch_unwind 保宿主，見
    // jc_platform::panic_hook 模組註解）；執行檔 panic 時由 hook 記一行 log
    // 後 abort，不印 backtrace。
    jc_platform::install_panic_hook("jc-cli");

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = jc_cli::run(&args, &mut std::io::stdout()) {
        eprintln!("jc-cli: {err}");
        std::process::exit(1);
    }
}
