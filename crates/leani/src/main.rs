//! `leani` コマンド。環境変数と引数を読み、`cli::main` の結果を終了コードにする。
//!
//! プロセス全体の状態に触るのはここだけにする。SIGINT のハンドラは `Ctx` の
//! フラグを立てるだけにし、フラグを確かめる箇所 (エンジンの応答待ち、入力の読み取り)
//! でフラグを読んで消す。SIGHUP と SIGTERM は別のスレッドで受け、子プロセスを
//! 止めてから終わる。

#![allow(clippy::print_stderr)]

use std::process::ExitCode;

use leani::boot::kill_tracked;
use leani::cli::{self, LineSource, Stdin};
use leani::term::Terminal;
use leani_read::places::Ctx;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

fn main() -> ExitCode {
    let ctx = Ctx::from_process();
    if let Err(e) = signal_hook::flag::register(SIGINT, ctx.interrupted.clone()) {
        eprintln!("leani: SIGINT のハンドラを登録できない: {e}");
    }
    stop_on_hangup(&ctx);
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let source = |repl: &_| -> Box<dyn LineSource> {
        match Terminal::open(&ctx, repl) {
            Some(term) => Box::new(term),
            None => Box::new(Stdin::new(&ctx)),
        }
    };
    match cli::main(&ctx, &argv, source) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(why) => {
            eprintln!("leani: {why}");
            ExitCode::from(1)
        }
    }
}

/// SIGHUP か SIGTERM を受けたら、起動した子プロセスのグループを止めてから、その
/// シグナルの既定の動作で終わる。
///
/// エンジンと lake は Ctrl-C が届かないように別のセッションで動くので、端末を
/// 閉じても SIGHUP が届かない。計算中のエンジンは stdin が閉じたことにも気づかず、
/// 止めないと残り続ける。行編集の途中なら端末が raw モードのままになるので、
/// 元に戻してから終わる。
fn stop_on_hangup(ctx: &Ctx) {
    let mut signals = match Signals::new([SIGHUP, SIGTERM]) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("leani: SIGHUP と SIGTERM のハンドラを登録できない: {e}");
            return;
        }
    };
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        if let Some(sig) = signals.forever().next() {
            kill_tracked(&ctx);
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = signal_hook::low_level::emulate_default_handler(sig);
            std::process::exit(128 + sig);
        }
    });
}
