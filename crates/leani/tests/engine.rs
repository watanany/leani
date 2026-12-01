//! `Engine` と `Repl` を直接呼ぶテスト。1 テストに数秒かかる。

mod common;

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use common::{
    Driver, FakeSearch, PANIC, Sink, cmd, die_once, fresh, interrupt_after_write, is_tactic,
    sandbox, with_info, with_panic,
};
use leani::cli::{Line, LineSource};
use leani::engine::{Engine, Hooked, Stage};
use leani::repl::Repl;
use leani_core::pure::{balanced, init_block};
use leani_core::types::{EngineFault, Json};
use leani_read::config::{EnvConfig, load_config, resolve};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::json;
use story::story;

/// 表示を受け取るだけの出口。エンジンを用意するときの表示はテストでは確かめない。
fn sink() -> Vec<u8> {
    Vec::new()
}

fn died_message(r: Result<impl std::fmt::Debug, EngineFault>) -> String {
    match r {
        Err(EngineFault::Died(why)) => why,
        other => panic!("Died にならない: {other:?}"),
    }
}

mod 起動時の確認 {
    //! ja: 起動時の確認
    //!
    //! boot と、エンジンの異常終了の報告。
    use super::*;

    /// ja: 解決できない import を指定して起動すると、import に失敗したと報告して起動を中止する
    #[story("G4")]
    #[test]
    fn 解決できない_import_を指定して起動すると_import_に失敗したと報告して起動を中止する() {
        let sb = sandbox();
        let cfg = EnvConfig::make(
            &sb.ctx,
            "bogus",
            None,
            &["NoSuchModuleXYZ".to_string()],
            None,
            None,
        );
        let mut eng = Engine::new(&sb.ctx, cfg, &mut sink()).expect("起動できない");
        let why = died_message(eng.boot());
        assert!(why.contains("import に失敗した"), "{why}");
    }

    /// ja: エンジンがシグナルで終了したあとにコマンドを送ると、報告にそのシグナルの名前を含める
    #[story("G4")]
    #[test]
    fn エンジンがシグナルで終了したあとにコマンドを送ると_報告にそのシグナルの名前を含める() {
        let sb = sandbox();
        let cfg = EnvConfig::make(&sb.ctx, "bogus", None, &[], None, None);
        let mut eng = Engine::new(&sb.ctx, cfg, &mut sink()).expect("起動できない");
        let pid = eng.pid().expect("プロセスが無い");
        kill(Pid::from_raw(pid.cast_signed()), Signal::SIGKILL).expect("kill");
        let why = died_message(eng.send_cmd("def after_kill := 1", true));
        assert!(why.contains("SIGKILL"), "{why}");
    }

    /// ja: :env で切り替えた先のエンジンが起動に失敗すると、そのプロセスを終了させ、元の環境で起動し直したエンジンは動いたままにする
    #[story("G4", "G5")]
    #[test]
    fn env_で切り替えた先のエンジンが起動に失敗すると_そのプロセスを終了させ_元の環境で起動し直したエンジンは動いたままにする()
     {
        // Engine を作った時点で repl は起動している。boot が失敗したあとに
        // Repl がエンジンを差し替えると、終了させる方法が無いままプロセスが残る。
        let mut repl = Driver::new();
        only_core(&mut repl);
        repl.feed(&[":env wide"]);

        let failed = repl.repl.failed_engines_mut();
        assert_eq!(failed.len(), 1, "boot に失敗したエンジンは 1 つ");
        assert!(!failed[0].alive(), "起動に失敗したエンジンが残った");
        assert!(
            repl.repl.eng_mut().alive(),
            "戻った先のエンジンまで終了させた"
        );
        assert_eq!(repl.repl.eng().cfg().name, "core", "元の環境に戻っていない");
    }
}

mod 式の評価 {
    //! ja: 式の評価
    use super::*;

    /// ja: 式を入力すると、評価した値を表示する
    #[story("A1")]
    #[test]
    fn 式を入力すると_評価した値を表示する() {
        let mut repl = Driver::new();
        assert!(repl.feed(&["1 + 1"]).contains('2'));
    }

    /// ja: 改ページを含む文字列の式を入力すると、その値を表示する
    #[story("A1", "C1")]
    #[test]
    fn 改ページを含む文字列の式を入力すると_その値を表示する() {
        // 完結の判定に送る文字列リテラルに \f と書くと、Lean が読めずに判定が
        // エラーになり、式を宣言として送ってしまう。
        let mut repl = Driver::new();
        let out = repl.feed(&["\"a\u{c}b\".length"]);
        assert!(out.lines().any(|l| l.trim() == "3"), "{out}");
    }

    /// ja: 文字列が 2 行にまたがる式を入力すると、文字列を変えずに評価した値を表示する
    #[story("A1")]
    #[test]
    fn 文字列が_2_行にまたがる式を入力すると_文字列を変えずに評価した値を表示する() {
        // #eval に包むときに 2 行目の先頭に空白を足すと、文字列の値が変わる。
        let mut repl = Driver::new();
        let out = repl.feed(&["\"Hello", "World\".length"]);
        assert!(out.lines().any(|l| l.trim() == "11"), "{out}");
    }

    /// ja: IO の式を入力すると、その action を実行して出力を表示する
    #[story("A1", "B1")]
    #[test]
    fn io_の式を入力すると_その_action_を実行して出力を表示する() {
        let mut repl = Driver::new();
        assert!(repl.feed(&["IO.println \"hi\""]).contains("hi"));
    }

    /// ja: Repr の無い項を入力すると、評価できない理由と型を表示する
    #[story("A2")]
    #[test]
    fn repr_の無い項を入力すると_評価できない理由と型を表示する() {
        // Nat -> Nat に Repr が無いので #eval できない。
        let mut repl = Driver::new();
        let out = repl.feed(&["Nat.succ"]);
        assert!(out.contains("Repr"), "{out}");
        assert!(out.contains("Nat.succ (n : Nat) : Nat"), "{out}");
    }

    /// ja: noncomputable な定数を入力すると、評価できない理由と型を表示する
    #[story("A2")]
    #[test]
    fn noncomputable_な定数を入力すると_評価できない理由と型を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["noncomputable def nc : Nat := Classical.choice ⟨1⟩"]);
        let out = repl.feed(&["nc"]);
        assert!(out.contains("noncomputable なので評価できない"), "{out}");
        assert!(out.contains("nc : Nat"), "{out}");
    }

    /// ja: BaseIO と IO の action を混ぜた do ブロックを入力すると、エラーにせず IO として実行する
    #[story("A1", "B1")]
    #[test]
    fn baseio_と_io_の_action_を混ぜた_do_ブロックを入力すると_エラーにせず_io_として実行する() {
        // IO.getEnv は BaseIO なので、Lean は do 全体を BaseIO と決めてしまい、
        // IO.println を書けなくなる。
        let mut repl = Driver::new();
        let out = repl.feed(&[
            "do let x ← IO.getEnv \"LEANI_NO_SUCH_VAR\"; IO.println s!\"none={x.isNone}\"",
        ]);
        assert!(out.contains("none=true"), "{out}");
        assert!(!out.to_lowercase().contains("error"), "{out}");
    }

    /// ja: do の外で ← を使った式を入力すると、do で包んでエラーにせず実行する
    #[story("A1", "B1")]
    #[test]
    fn do_の外で_を使った式を入力すると_do_で包んでエラーにせず実行する() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("note.txt");
        std::fs::write(&path, "from file\n").expect("write");
        let out = repl.feed(&[&format!(
            "IO.print (← IO.FS.readFile \"{}\")",
            path.display()
        )]);
        assert!(out.contains("from file"), "{out}");
        assert!(!out.to_lowercase().contains("error"), "{out}");
    }

    /// ja: do で始まる名前の関数に ← を使った式を渡すと、do で包んで値を表示する
    #[story("A1", "B1")]
    #[test]
    fn do_で始まる名前の関数に_を使った式を渡すと_do_で包んで値を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[
            "def double (n : Nat) : IO Nat := pure (2 * n)",
            "double (← pure 3)",
        ]);
        assert!(out.contains('6'), "{out}");
        assert!(!out.to_lowercase().contains("error"), "{out}");
    }

    /// ja: BaseIO の action に ← を使った式を入力すると、エラーにせず IO として実行する
    #[story("A1", "B1")]
    #[test]
    fn baseio_の_action_に_を使った式を入力すると_エラーにせず_io_として実行する() {
        let mut repl = Driver::new();
        let out =
            repl.feed(&["IO.println s!\"none={(← IO.getEnv \"LEANI_NO_SUCH_VAR\").isNone}\""]);
        assert!(out.contains("none=true"), "{out}");
        assert!(!out.to_lowercase().contains("error"), "{out}");
    }

    /// ja: ← を含む式がエラーになると、元の入力の中のエラーの位置を表示する
    #[story("A5")]
    #[test]
    fn を含む式がエラーになると_元の入力の中のエラーの位置を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&["IO.println (← pure (1 + true))"]);
        // 1 + true の位置。do で包んだ分 (1 行 4 桁) を戻していなければずれる。
        assert!(
            out.contains("1:21  IO.println (← pure (1 + true))"),
            "{out}"
        );
        let caret = format!("\n{}{}\n", " ".repeat(26), "^".repeat(8));
        assert!(out.contains(&caret), "{out}");
    }

    /// ja: ファイルを読む do ブロックを入力すると、ファイルの中身を表示する
    #[story("B1")]
    #[test]
    fn ファイルを読む_do_ブロックを入力すると_ファイルの中身を表示する() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("note.txt");
        std::fs::write(&path, "from file\n").expect("write");
        let out = repl.feed(&[&format!(
            "do let s ← IO.FS.readFile \"{}\"; IO.print s",
            path.display()
        )]);
        assert!(out.contains("from file"), "{out}");
    }

    /// ja: プロセスを起動する do ブロックを入力すると、エラーにせずプロセスの出力を表示する
    #[story("B1")]
    #[test]
    fn プロセスを起動する_do_ブロックを入力すると_エラーにせずプロセスの出力を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[
            "do let r ← IO.Process.output {cmd := \"echo\", args := #[\"hi\"]}; IO.print r.stdout",
        ]);
        assert!(out.contains("hi"), "{out}");
        assert!(!out.to_lowercase().contains("error"), "{out}");
    }
}

mod 複数行の宣言 {
    //! ja: 複数行の宣言
    use super::*;

    /// ja: 複数行の宣言のあとに空行を入力すると、まとめて 1 つの宣言として実行する
    #[story("C1")]
    #[test]
    fn 複数行の宣言のあとに空行を入力すると_まとめて_1_つの宣言として実行する() {
        let mut repl = Driver::new();
        repl.block(&[
            "def fib : Nat -> Nat",
            "  | 0 => 0",
            "  | 1 => 1",
            "  | n+2 => fib n + fib (n+1)",
        ]);
        assert!(repl.feed(&["fib 10"]).contains("55"));
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: 宣言を 1 行で入力した直後にインデントした行を入力すると、その宣言の続きとして扱う
    #[story("C2")]
    #[test]
    fn 宣言を_1_行で入力した直後にインデントした行を入力すると_その宣言の続きとして扱う() {
        let mut repl = Driver::new();
        repl.feed(&["def three := 1"]);
        repl.block(&["  + 2"]);
        assert!(repl.feed(&["three"]).contains('3'));
        assert_eq!(
            repl.declarations().len(),
            1,
            "前の入力の続きとして扱わずに 2 件になった"
        );
    }

    /// ja: 空行で確定したブロックの直後にインデントした行を入力すると、そのブロックの続きとして扱う
    #[story("C2")]
    #[test]
    fn 空行で確定したブロックの直後にインデントした行を入力すると_そのブロックの続きとして扱う() {
        let mut repl = Driver::new();
        repl.block(&["def pick : Nat → Nat", "  | 0 => 10"]);
        repl.block(&["  | _ => 20"]);
        assert!(repl.feed(&["pick 3"]).contains("20"));
        assert_eq!(
            repl.declarations().len(),
            1,
            "前の入力の続きとして扱わずに 2 件になった"
        );
    }

    /// ja: コメントだけの行と空行を入力すると、何も表示せず、宣言を環境に加えない
    #[story("C9")]
    #[test]
    fn コメントだけの行と空行を入力すると_何も表示せず_宣言を環境に加えない() {
        let mut repl = Driver::new();
        let out = repl.feed(&["-- メモ", ""]);
        assert_eq!(out.trim(), "", "何か表示した: {out:?}");
        assert!(repl.declarations().is_empty());
    }

    /// ja: 複数行のブロックコメントだけを入力すると、何も表示せず、宣言を環境に加えない
    #[story("C9")]
    #[test]
    fn 複数行のブロックコメントだけを入力すると_何も表示せず_宣言を環境に加えない() {
        let mut repl = Driver::new();
        let out = repl.feed(&["/- メモ", "  続き -/", ""]);
        assert_eq!(out.trim(), "", "何か表示した: {out:?}");
        assert!(repl.declarations().is_empty());
    }

    /// ja: コメントだけの行のあとに宣言を入力すると、その宣言を環境に加える
    #[story("C9")]
    #[test]
    fn コメントだけの行のあとに宣言を入力すると_その宣言を環境に加える() {
        let mut repl = Driver::new();
        repl.feed(&["-- メモ", "def memo := 5"]);
        assert!(repl.feed(&["memo"]).contains('5'));
    }

    /// ja: エラーになる宣言を入力すると、その宣言を環境に加えない
    #[story("C1")]
    #[test]
    fn エラーになる宣言を入力すると_その宣言を環境に加えない() {
        let mut repl = Driver::new();
        repl.feed(&["def broken : Nat := \"oops\""]);
        assert!(repl.declarations().is_empty());
    }

    /// ja: 空行を含む入力を :{ と :} で囲むと、:} を入力するまで実行せず 1 つの宣言として実行する
    #[story("C6")]
    #[test]
    fn 空行を含む入力を_と_で囲むと_を入力するまで実行せず_1_つの宣言として実行する() {
        let mut repl = Driver::new();
        repl.feed(&[":{", "def gap : Nat :=", "", "  5"]);
        assert!(repl.declarations().is_empty(), ":}} の前に実行した");
        repl.feed(&[":}"]);
        assert!(repl.feed(&["gap"]).contains('5'));
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: :{ のすぐあとに :} を入力すると、何も実行せず何も表示しない
    #[story("C6")]
    #[test]
    fn のすぐあとに_を入力すると_何も実行せず何も表示しない() {
        let mut repl = Driver::new();
        assert_eq!(repl.feed(&[":{", ":}"]), "");
        assert!(repl.declarations().is_empty());
    }
}

mod ノートブックのセルの終わり {
    //! ja: ノートブックのセルの終わり
    use super::*;

    /// ja: 入力途中の宣言があるときにセルが終わると、その宣言を実行する
    #[story("J1")]
    #[test]
    fn 入力途中の宣言があるときにセルが終わると_その宣言を実行する() {
        let mut repl = Driver::new();
        repl.feed(&["def cellEnd : Nat :=", "  7"]);
        assert!(repl.declarations().is_empty(), "セルの終わりの前に実行した");
        repl.feed_with("end_block", Repl::end_block);
        assert_eq!(repl.declarations().len(), 1);
        assert!(repl.feed(&["cellEnd"]).contains('7'));
    }

    /// ja: :} で閉じていないブロックがあるときにセルが終わると、実行せずに :} が無いと表示する
    #[story("J1", "C6")]
    #[test]
    fn で閉じていないブロックがあるときにセルが終わると_実行せずに_が無いと表示する() {
        let mut repl = Driver::new();
        repl.feed(&[":{", "def unclosed := 1"]);
        let out = repl.feed_with("end_block", Repl::end_block);
        assert!(out.contains(":} が無い"), "{out}");
        assert!(repl.declarations().is_empty());
        assert!(!repl.repl.explicit());
        assert!(repl.repl.buf().is_empty());
    }
}

/// 決めた行を順に返し、尽きたら入力の終わりを返す入力。
struct Script(std::vec::IntoIter<&'static str>);

impl LineSource for Script {
    fn read_line(&mut self, _prompt: &str) -> Line {
        match self.0.next() {
            Some(line) => Line::Text(line.to_string()),
            None => Line::End,
        }
    }
}

mod 入力の終わり {
    //! ja: 入力の終わり
    //!
    //! パイプの EOF と端末の Ctrl-D。どちらも `Line::End` になる。
    use super::*;

    /// `lines` を `cli::run` に渡す。戻り値は、`run` の結果、表示、宣言の数。
    fn run(lines: Vec<&'static str>) -> (Result<i32, String>, String, usize) {
        let sb = sandbox();
        let table = load_config(&sb.ctx.config).expect("config");
        let cfg = resolve(&sb.ctx, None, None, &[], &table).expect("resolve");
        let out = Sink::default();
        let search = FakeSearch::default();
        let repl = Repl::new(&sb.ctx, cfg, None, Box::new(out.clone()), Box::new(search))
            .expect("起動できない");
        let repl = Mutex::new(repl);
        let got = leani::cli::run(&repl, &mut Script(lines.into_iter()));
        let mut repl = repl.into_inner().expect("repl");
        let decls = repl.eng().log().len();
        repl.close();
        let shown = out.0.lock().expect("sink").clone();
        (got, shown, decls)
    }

    /// ja: 入力途中のブロックがあるときに入力が終わると、そのブロックを実行する
    #[story("C6", "F4")]
    #[test]
    fn 入力途中のブロックがあるときに入力が終わると_そのブロックを実行する() {
        // ファイルの末尾に空行が無いと、最後のブロックは入力途中のまま EOF になる。
        // 捨てると、ファイルの最後の宣言だけが表示なしに実行されない。
        let (got, out, _) = run(vec!["#eval", "  41 + 1"]);
        assert_eq!(got, Ok(0));
        assert!(out.lines().any(|l| l.trim() == "42"), "{out}");
    }

    /// ja: :} で閉じていないブロックがあるときに入力が終わると、実行せずに :} が無いと表示する
    #[story("C6")]
    #[test]
    fn で閉じていないブロックがあるときに入力が終わると_実行せずに_が無いと表示する() {
        // `:}` を書き忘れたのか、ここで終わるつもりだったのかは区別できない。
        let (got, out, decls) = run(vec![":{", "def unclosed := 1"]);
        assert_eq!(got, Ok(0));
        assert!(out.contains(":} が無い"), "{out}");
        assert_eq!(decls, 0);
    }
}

mod エンジンの異常終了からの復旧 {
    //! ja: エンジンの異常終了からの復旧
    use super::*;

    /// ja: 宣言の実行中にエンジンが異常終了すると、再起動して、送っていた宣言を含めて再実行する
    #[story("F1")]
    #[test]
    fn 宣言の実行中にエンジンが異常終了すると_再起動して_送っていた宣言を含めて再実行する() {
        let mut repl = Driver::new();
        repl.feed(&["def survivor := 9"]);
        let mut crashed = false;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if !crashed && cmd(obj).starts_with("def afterCrash") => {
                crashed = true;
                Hooked::Kill
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["def afterCrash := 3"]);
        assert!(out.contains("再起動する"), "{out}");
        assert!(out.contains("1 件を再実行"), "{out}");
        assert!(
            repl.feed(&["survivor"]).contains('9'),
            "replay されていない"
        );
        assert!(
            repl.feed(&["afterCrash"]).contains('3'),
            "異常終了のときに送っていた宣言が再実行されていない"
        );
        assert_eq!(
            repl.declarations(),
            ["def survivor := 9", "def afterCrash := 3"]
        );
    }

    /// ja: 中断のあとの再実行をもう一度中断すると、そのあとの入力には正しい値を表示する
    #[story("A4", "F1")]
    #[test]
    fn 中断のあとの再実行をもう一度中断すると_そのあとの入力には正しい値を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["def before := 5"]);
        let second = Arc::new(AtomicBool::new(false));
        let hit = second.clone();
        let mut first = false;
        repl.hook(move |stage| {
            let Stage::Written(obj) = stage else {
                return Hooked::Pass;
            };
            if !first && cmd(obj) == "#eval 0" {
                first = true;
                return Hooked::Interrupt;
            }
            // replay で宣言を送った直後にも中断する。
            if first && !hit.load(SeqCst) && cmd(obj) == "def before := 5" {
                hit.store(true, SeqCst);
                return Hooked::Interrupt;
            }
            Hooked::Pass
        });
        repl.feed(&["#eval 0"]);
        assert!(second.load(SeqCst), "replay の途中で中断していない");
        assert!(repl.feed(&["before"]).contains('5'));
        assert!(repl.feed(&["1 + 1"]).contains('2'));
    }

    /// ja: 宣言の実行でエンジンが PANIC すると、PANIC の内容を警告に表示し、宣言を環境に加えない
    #[story("F1")]
    #[test]
    fn 宣言の実行でエンジンが_panic_すると_panic_の内容を警告に表示し_宣言を環境に加えない() {
        // PANIC したあとのエンジンは状態がおかしくなっている可能性があるので、結果を
        // 普通の結果として扱わない。
        let mut repl = Driver::new();
        repl.hook(|stage| match stage {
            Stage::Before(obj) if cmd(obj).starts_with("def panicked") => Hooked::Reply(json!({
                "env": 99,
                "messages": [{ "severity": "info", "data": PANIC }],
            })),
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["def panicked := 1"]);
        assert!(out.contains("PANIC した"), "{out}");
        assert!(out.contains("PANIC at Foo.bar"), "{out}");
        assert!(repl.declarations().is_empty());
    }

    /// ja: 式の評価でエンジンが PANIC すると、結果の代わりに警告を表示する
    #[story("F1")]
    #[test]
    fn 式の評価でエンジンが_panic_すると_結果の代わりに警告を表示する() {
        let mut repl = Driver::new();
        repl.hook(|stage| match stage {
            Stage::Before(obj)
                if cmd(obj).starts_with("#eval\n") && cmd(obj).contains("panicky") =>
            {
                Hooked::Reply(json!({
                    "messages": [{ "severity": "info", "data": format!("42\n{PANIC}") }],
                }))
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["panicky + 1"]);
        assert!(out.contains("PANIC した"), "{out}");
        assert!(!out.contains("42"), "{out}");
    }

    /// ja: 式、do ブロック、宣言のどれでエンジンが PANIC しても警告する
    #[story("F1")]
    #[test]
    fn 式_do_ブロック_宣言のどれでエンジンが_panic_しても警告する() {
        // 呼び出し側で検査を書き忘れた経路を見つけるため、エンジンとのやりとりの
        // 1 か所で応答に PANIC を足す。
        type Hit = fn(&str) -> bool;
        let cases: [(&str, Hit); 3] = [
            ("panicky + 1", |c| c.starts_with("#eval\n")),
            (
                "do let x ← IO.getEnv \"LEANI_NO_SUCH_VAR\"; IO.println s!\"{x}\"",
                |c| c.starts_with("#eval show IO"),
            ),
            ("def panicked := 1", |c| c.starts_with("def panicked")),
        ];
        let mut repl = Driver::new();
        for (line, hit) in cases {
            repl.hook(move |stage| match stage {
                Stage::Read(obj, resp) if hit(cmd(obj)) => Hooked::Reply(with_panic(resp)),
                _ => Hooked::Pass,
            });
            let out = repl.feed(&[line]);
            assert!(out.contains("PANIC した"), "{line}: {out}");
            assert!(repl.declarations().is_empty(), "{line}");
        }
    }

    /// ja: 毎回エンジンを異常終了させる宣言を送ると、再実行でも異常終了したと表示し、前の宣言を残す
    #[story("F1")]
    #[test]
    fn 毎回エンジンを異常終了させる宣言を送ると_再実行でも異常終了したと表示し_前の宣言を残す() {
        // 同じ入力でエンジンが毎回異常終了する場合。再実行でも終了したあとに
        // 再起動しないと、終了したプロセスが残り、次の入力もすべて失敗する。
        let mut repl = Driver::new();
        repl.feed(&["def before := 5"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if cmd(obj).starts_with("def poison") => Hooked::Kill,
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["def poison := 1"]);
        assert!(out.contains("再実行してもエンジンが異常終了した"), "{out}");
        assert_eq!(repl.declarations(), ["def before := 5"]);
        assert!(repl.feed(&["before"]).contains('5'));
    }

    /// ja: 再起動を中断したあとに :restart を実行すると、宣言を再実行する
    #[story("A4", "F1")]
    #[test]
    fn 再起動を中断したあとに_restart_を実行すると_宣言を再実行する() {
        let mut repl = Driver::new();
        repl.feed(&["def before := 5"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Interrupt,
            _ => Hooked::Pass,
        });
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("再起動を中断した"), "{out}");

        repl.unhook();
        assert!(repl.feed(&[":restart"]).contains("1 件を再実行"));
        assert!(repl.feed(&["before"]).contains('5'));
    }

    /// ja: ファイルの読み込み直しで再起動を中断したあとに :restart を実行すると、ファイルと宣言を戻す
    #[story("A4", "F1")]
    #[test]
    fn ファイルの読み込み直しで再起動を中断したあとに_restart_を実行すると_ファイルと宣言を戻す() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib.lean", "def libA := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&["def usesA := libA + 1"]);

        interrupt_after_write(&mut repl, |o| cmd(o).contains("def libA"));
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("再起動を中断した"), "{out}");
        // 読み込み直せなかった理由として報告すると、宣言の再実行まで進んで、
        // 止めたエンジンに送ることになる。
        assert!(!out.contains("再実行"), "{out}");
        assert_eq!(repl.repl.eng().unplayed(), ["def usesA := libA + 1"]);

        repl.unhook();
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("1 件を再実行"), "{out}");
        assert!(repl.feed(&["usesA"]).contains("11"));
    }
}

mod エンジンを再起動できないとき {
    //! ja: エンジンを再起動できないとき
    //!
    //! boot が失敗することもある。leani は報告して続ける (異常終了しない)。
    use super::*;

    /// ja: :restart のときにエンジンが起動に失敗すると、再起動できなかったと表示する
    #[story("F1")]
    #[test]
    fn restart_のときにエンジンが起動に失敗すると_再起動できなかったと表示する() {
        let mut repl = Driver::new();
        repl.feed(&["def kept := 4"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Kill,
            _ => Hooked::Pass,
        });
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("再起動できなかった"), "{out}");
    }

    /// ja: 再起動に失敗すると、宣言を保留にし、次の :restart で再実行する
    #[story("F1")]
    #[test]
    fn 再起動に失敗すると_宣言を保留にし_次の_restart_で再実行する() {
        // 捨てると、原因を直して再実行しても replay できなくなる。ただし log には
        // 残せない (env が無いので「環境に含まれている宣言」ではない)。
        let mut repl = Driver::new();
        repl.feed(&["def kept := 4"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Kill,
            _ => Hooked::Pass,
        });
        repl.feed(&[":restart"]);
        assert_eq!(repl.repl.eng().unplayed(), ["def kept := 4"]);
        assert!(repl.repl.eng().log().is_empty());

        repl.unhook();
        assert!(repl.feed(&[":restart"]).contains("1 件を再実行"));
        assert!(repl.feed(&["kept"]).contains('4'));
    }
}

mod replay_が途中で止まったとき {
    //! ja: replay が途中で止まったとき
    //!
    //! 実行できなかった宣言は保留しておくが、環境に含まれている宣言の並び (log) には
    //! 混ぜない。log は env のスタックと 1 対 1 に対応していて、混ぜると :undo と
    //! sorry の置き換えが別の宣言を消してしまう。
    use super::*;

    /// ja: :restart の再実行を中断すると、残りの宣言を保留にし、環境の宣言に含めない
    #[story("F1", "F2")]
    #[test]
    fn restart_の再実行を中断すると_残りの宣言を保留にし_環境の宣言に含めない() {
        let mut repl = Driver::new();
        for one in ["def r1 := 1", "def r2 := 2", "def r3 := 3"] {
            repl.feed(&[one]);
        }

        interrupt_after_write(&mut repl, |o| cmd(o).starts_with("def r2"));
        let out = repl.feed(&[":restart"]); // Driver が毎行 INVARIANTS を見る

        assert!(out.contains("再実行しなかった宣言: 2 件"), "{out}");
        assert_eq!(repl.declarations(), ["def r1 := 1"]);
        // env に無いものを :save が書くと、書き出したファイルがエラーになる。
        assert_eq!(repl.repl.eng().sources(), ["def r1 := 1"]);
        assert_eq!(repl.repl.eng().unplayed(), ["def r2 := 2", "def r3 := 3"]);
    }

    /// ja: :restart をもう一度実行すると、保留にした宣言を再実行する
    #[story("F1", "F2")]
    #[test]
    fn restart_をもう一度実行すると_保留にした宣言を再実行する() {
        let mut repl = Driver::new();
        for one in ["def s1 := 1", "def s2 := 2"] {
            repl.feed(&[one]);
        }

        let mut hit = false;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if !hit && cmd(obj).starts_with("def s2") => {
                hit = true;
                Hooked::Kill
            }
            _ => Hooked::Pass,
        });
        repl.feed(&[":restart"]);
        repl.unhook(); // エンジンを直してから再実行する

        let out = repl.feed(&[":restart"]);
        assert!(out.contains("宣言 2 件"), "{out}");
        assert!(repl.feed(&["#check @s2"]).contains("s2 : Nat"));
        assert!(repl.repl.eng().unplayed().is_empty());
    }

    /// ja: 異常終了のあとの再実行を Ctrl-C で中断すると、入力した行を実行せず、そのことを表示する
    #[story("A4", "F1")]
    #[test]
    fn 異常終了のあとの再実行を_ctrl_c_で中断すると_入力した行を実行せず_そのことを表示する() {
        // ユーザーは再実行を止めたいので、入力した行も送らない。送ると、止めた
        // はずのエンジンに書いて「再実行しても異常終了した」と表示し、もう一度
        // 再起動する。
        let mut repl = Driver::new();
        for one in ["def r1 := 1", "def r2 := 2", "def r3 := 3"] {
            repl.feed(&[one]);
        }

        let (mut died, mut hit) = (false, false);
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if !died && cmd(obj).starts_with("def r4") => {
                died = true;
                Hooked::Kill
            }
            Stage::Written(obj) if died && !hit && cmd(obj).starts_with("def r2") => {
                hit = true;
                Hooked::Interrupt
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["def r4 := 4"]);
        repl.unhook();

        assert!(out.contains("再実行を中断した"), "{out}");
        assert!(out.contains("入力した行は実行しなかった"), "{out}");
        assert!(!out.contains("再実行しても"), "{out}");
        assert_eq!(out.matches("件を再実行した").count(), 1, "{out}");
        assert_eq!(repl.declarations(), ["def r1 := 1"]);
        assert_eq!(repl.repl.eng().unplayed(), ["def r2 := 2", "def r3 := 3"]);
    }
}

mod 内部エラーが起きたとき {
    //! ja: 内部エラーが起きたとき
    //!
    //! 想定外の panic は「内部エラー」として表示し、セッションを続ける。
    use super::*;

    /// ja: 宣言を送る途中で leani が panic すると、内部エラーと表示して前の宣言を再実行する
    #[story("F1")]
    #[test]
    fn 宣言を送る途中で_leani_が_panic_すると_内部エラーと表示して前の宣言を再実行する() {
        let mut repl = Driver::new();
        repl.feed(&["def before := 5"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if cmd(obj).starts_with("def boom") => {
                panic!("わざと panic した")
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed_with("feed_line", |r| {
            r.feed_line("def boom := 1");
        });
        assert!(out.contains("内部エラー: わざと panic した"), "{out}");
        assert!(out.contains("1 件を再実行"), "{out}");
        assert_eq!(repl.declarations(), ["def before := 5"]);
        assert!(repl.feed(&["before"]).contains('5'));
    }
}

/// テストの一時ディレクトリにファイルを置いて、そのパスを返す。
fn file(repl: &Driver, name: &str, text: &str) -> String {
    let path = repl.tmp().join(name);
    std::fs::write(&path, text).expect("write");
    path.display().to_string()
}

/// init ファイルを置いて実行する。
fn init_with(repl: &mut Driver, text: &str) -> String {
    let path = file(repl, "init.lean", text);
    repl.repl.set_init(&path);
    repl.feed_with("apply_init", |r| r.apply_init());
    path
}

/// core 以外の環境の boot を失敗させる。import が成功するかは
/// boot するまで分からないので、wide の起点の環境を作る要求でエンジンを止める。
/// 差し込み口は `:env` が新しいエンジンに引き継ぐ。
fn only_core(repl: &mut Driver) {
    repl.hook(|stage| match stage {
        Stage::Before(obj) if fresh(obj) && cmd(obj).contains("Lean.Elab.Frontend") => Hooked::Kill,
        _ => Hooked::Pass,
    });
}

/// どの環境の boot も失敗させる。
fn no_boot(repl: &mut Driver) {
    repl.hook(|stage| match stage {
        Stage::Before(obj) if fresh(obj) => Hooked::Kill,
        _ => Hooked::Pass,
    });
}

/// 設定ファイルに環境を 1 つ書き足す。
fn add_env(repl: &Driver, text: &str) {
    let config = repl.tmp().join("config.toml");
    let mut conf = std::fs::read_to_string(&config).expect("read config");
    conf.push_str(text);
    std::fs::write(&config, conf).expect("write config");
}

/// 起動したシェルの toolchain を使わずに、dir で lake を実行する。
fn lake(dir: &std::path::Path, args: &[&str]) {
    let got = std::process::Command::new("lake")
        .args(args)
        .current_dir(dir)
        .env_remove("ELAN_TOOLCHAIN")
        .env_remove("LEAN_PATH")
        .output()
        .expect("lake");
    assert!(
        got.status.success(),
        "lake {args:?}: {}",
        String::from_utf8_lossy(&got.stderr)
    );
}

mod 起動したあとの変更 {
    //! ja: 起動したあとの変更
    //!
    //! 原因を直してから :restart すれば、leani を起動し直さずに続けられる。
    use super::*;

    /// ja: Lake プロジェクトの環境で依存を足してから :restart を実行し、その依存を import したファイルを :l で読み込むと、依存の宣言を評価する
    #[story("G6")]
    #[test]
    fn lake_プロジェクトの環境で依存を足してから_restart_を実行し_その依存を_import_したファイルを_l_で読み込むと_依存の宣言を評価する()
     {
        let mut repl = Driver::new();
        let tc = format!("{}\n", repl.repl.eng().toolchain());
        let dep = repl.tmp().join("dep");
        let proj = repl.tmp().join("proj");
        for dir in [&dep, &proj] {
            std::fs::create_dir(dir).expect("mkdir");
            std::fs::write(dir.join("lean-toolchain"), &tc).expect("write");
        }
        std::fs::write(
            dep.join("lakefile.toml"),
            "name = \"dep\"\n\n[[lean_lib]]\nname = \"Dep\"\n",
        )
        .expect("write");
        std::fs::write(dep.join("Dep.lean"), "def depValue := 7\n").expect("write");
        lake(&dep, &["build", "Dep"]);
        std::fs::write(proj.join("lakefile.toml"), "name = \"proj\"\n").expect("write");
        add_env(
            &repl,
            &format!(
                "\n[env.proj]\nimports = []\nproject = \"{}\"\n",
                proj.display()
            ),
        );
        repl.feed(&[":env proj"]);

        // 起動したあとに依存を足す。
        std::fs::write(
            proj.join("lakefile.toml"),
            format!(
                "name = \"proj\"\n\n[[require]]\nname = \"dep\"\npath = \"{}\"\n",
                dep.display()
            ),
        )
        .expect("write");
        lake(&proj, &["update"]);
        repl.feed(&[":restart"]);

        let used = repl.tmp().join("use.lean");
        std::fs::write(&used, "import Dep\n\ndef viaDep := depValue\n").expect("write");
        let out = repl.feed(&[&format!(":l {}", used.display())]);
        assert!(repl.feed(&["viaDep"]).contains('7'), "{out}");
    }
}

mod ファイルの読み書き {
    //! ja: ファイルの読み書き
    use super::*;

    /// ja: ファイルを指定して leani を起動すると、そのファイルの宣言を読み込む
    #[story("B4")]
    #[test]
    fn ファイルを指定して_leani_を起動すると_そのファイルの宣言を読み込む() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("preload.lean");
        std::fs::write(&path, "def preloaded := 11\n").expect("write");
        let mut driver = Driver::preload(&path.display().to_string());
        assert!(driver.feed(&["preloaded"]).contains("11"));
    }

    /// ja: :save で書き出したファイルを :l で読み込むと、書き出した宣言を戻す
    #[story("B3", "B4")]
    #[test]
    fn save_で書き出したファイルを_l_で読み込むと_書き出した宣言を戻す() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("saved.lean").display().to_string();
        repl.feed(&["def saved := 7"]);
        assert!(repl.feed(&[&format!(":save {path}")]).contains(&path));
        assert!(
            std::fs::read_to_string(&path)
                .expect("read")
                .contains("def saved := 7")
        );
        repl.feed(&[":reset"]);
        repl.feed(&[&format!(":l {path}")]);
        assert!(repl.feed(&["saved"]).contains('7'));
    }

    /// ja: :l で送ったファイルにエンジンが message だけの応答を返すと、そのメッセージを表示し、今の環境を残す
    #[story("B4", "F1")]
    #[test]
    fn l_で送ったファイルにエンジンが_message_だけの応答を返すと_そのメッセージを表示し_今の環境を残す()
     {
        // repl はリクエスト全体を拒否すると {"message": ...} を返し、messages も env も
        // 付けない。これを成功として扱うと、env の無い応答で今の環境を置き換える。
        let mut repl = Driver::new();
        repl.feed(&["def kept := 3"]);
        let path = file(&repl, "refused.lean", "def refused := 1\n");
        repl.hook(|stage| match stage {
            Stage::Before(obj) if cmd(obj).contains("def refused") => {
                Hooked::Reply(json!({ "message": "Unknown environment." }))
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&[&format!(":l {path}")]);
        assert!(out.contains("Unknown environment."), "{out}");
        repl.unhook();
        assert!(repl.feed(&["kept"]).contains('3'));
    }

    /// ja: エラーのあるファイルを :l で読み込むと、読み込めなかったと表示し、今の環境を残す
    #[story("B4", "F1")]
    #[test]
    fn エラーのあるファイルを_l_で読み込むと_読み込めなかったと表示し_今の環境を残す() {
        // env を捨てたまま戻さないと、以後の入力が import 無しの環境に送られて
        // 何を書いてもエラーになる。
        let mut repl = Driver::new();
        let broken = file(&repl, "broken.lean", "def broken : Nat := \"oops\"\n");
        repl.feed(&["def before := 5"]);
        assert!(
            repl.feed(&[&format!(":l {broken}")])
                .contains("読み込めなかった")
        );
        assert!(repl.feed(&["before"]).contains('5'));
    }

    /// ja: ディレクトリを :l で読み込むと、ファイルが無いとは表示せず、読めないと表示する
    #[story("B4")]
    #[test]
    fn ディレクトリを_l_で読み込むと_ファイルが無いとは表示せず_読めないと表示する() {
        let mut repl = Driver::new();
        let dir = repl.tmp().display().to_string();
        let out = repl.feed(&[&format!(":l {dir}")]);
        assert!(out.contains(&format!("読めない: {dir}")), "{out}");
        assert!(!out.contains("ファイルが無い"), "{out}");
    }

    /// ja: エラーのあるファイルを :l で読み込むと、エラーの位置をファイルの中の行番号で表示する
    #[story("B4")]
    #[test]
    fn エラーのあるファイルを_l_で読み込むと_エラーの位置をファイルの中の行番号で表示する() {
        // エンジンには import の行を前に付けて送るので、エンジンが返す行番号はその分だけ大きい。
        let mut repl = Driver::new();
        let path = file(
            &repl,
            "third.lean",
            "def first := 1\n\ndef third : Nat := \"oops\"\n",
        );
        let out = repl.feed(&[&format!(":l {path}")]);
        assert!(out.contains("3:20  def third"), "{out}");
    }

    /// ja: 読む権限の無いファイルを :l で読み込むと、読めないと表示する
    #[story("B4")]
    #[test]
    fn 読む権限の無いファイルを_l_で読み込むと_読めないと表示する() {
        use std::os::unix::fs::PermissionsExt;
        let mut repl = Driver::new();
        let path = file(&repl, "locked.lean", "def x := 1\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        assert!(repl.feed(&[&format!(":l {path}")]).contains("読めない"));
    }

    /// ja: :l で読み込んだファイルを編集してから :r を実行すると、編集後の宣言を読み込む
    #[story("B4")]
    #[test]
    fn l_で読み込んだファイルを編集してから_r_を実行すると_編集後の宣言を読み込む() {
        let mut repl = Driver::new();
        let path = file(&repl, "edited.lean", "def edited := 1\n");
        repl.feed(&[&format!(":l {path}")]);
        std::fs::write(&path, "def edited := 2\n").expect("write");
        repl.feed(&[":r"]);
        let out = repl.feed(&["edited"]);
        assert!(out.contains('2'), "{out}");
    }

    /// ja: ファイルを読み込んでいないときに :r を実行すると、入力した宣言をすべて消す
    #[story("B4", "F2")]
    #[test]
    fn ファイルを読み込んでいないときに_r_を実行すると_入力した宣言をすべて消す() {
        let mut repl = Driver::new();
        repl.feed(&["def gone := 1"]);
        repl.feed(&[":r"]);
        assert!(repl.declarations().is_empty());
    }
}

mod 宣言の組み立て {
    //! ja: 宣言の組み立て
    //!
    //! 前に実行した宣言を次の宣言から呼べる。REPL 上で少しずつ組み立てる。
    use super::*;

    /// ja: 前の宣言を呼ぶ宣言を評価すると、その値を表示する
    #[story("B2")]
    #[test]
    fn 前の宣言を呼ぶ宣言を評価すると_その値を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["def step1 (n : Nat) := n * 2"]);
        repl.feed(&["def step2 (n : Nat) := step1 n + 1"]);
        assert!(repl.feed(&["#eval step2 5"]).contains("11"));
    }

    /// ja: :save を実行すると、宣言を実行した順に書き出す
    #[story("B2", "B3")]
    #[test]
    fn save_を実行すると_宣言を実行した順に書き出す() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("grown.lean").display().to_string();
        repl.feed(&["def step1 (n : Nat) := n * 2"]);
        repl.feed(&["def step2 (n : Nat) := step1 n + 1"]);
        repl.feed(&[&format!(":save {path}")]);

        let text = std::fs::read_to_string(&path).expect("read");
        // 順番が入れ替わると lean でエラーになる (Lean は前方参照を許さない)。
        assert!(text.find("def step1") < text.find("def step2"), "{text}");
    }
}

mod コマンドの一覧 {
    //! ja: コマンドの一覧
    use super::*;

    /// ja: :help を実行すると、コマンドの一覧を表示する
    #[story("H1")]
    #[test]
    fn help_を実行すると_コマンドの一覧を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[":help"]);
        assert!(out.contains(":prove"), "{out}");
        assert!(out.contains(":env"), "{out}");
    }

    /// ja: 証明モードで :help を実行すると、証明モードのヘルプを表示する
    #[story("H1")]
    #[test]
    fn 証明モードで_help_を実行すると_証明モードのヘルプを表示する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem t5 : 1 = 1 := by sorry", ":prove"]);
        assert!(repl.feed(&[":help"]).contains("1 回の入力が 1 タクティク"));
    }

    /// ja: 無いコマンドを入力すると、不明なコマンドと表示してセッションを続ける
    #[story("H1")]
    #[test]
    fn 無いコマンドを入力すると_不明なコマンドと表示してセッションを続ける() {
        let mut repl = Driver::new();
        assert!(repl.feed(&[":nosuch"]).contains("不明なコマンド: :nosuch"));
        assert!(repl.feed(&["1 + 1"]).contains('2'));
    }

    /// ja: :abbrev に記号か略記の先頭を渡すと、合う略記を表示し、無ければ無いと表示する
    #[story("C7")]
    #[test]
    fn abbrev_に記号か略記の先頭を渡すと_合う略記を表示し_無ければ無いと表示する() {
        let mut repl = Driver::new();
        assert!(repl.feed(&[":abbrev →"]).contains("\\to"));
        assert!(
            repl.feed(&[":abbrev nosuch"])
                .contains("nosuch で始まる略記は無い")
        );
        assert!(
            repl.feed(&[":abbrev あ"])
                .contains("あ を入力する略記は無い")
        );
    }
}

mod 実行時間 {
    //! ja: 実行時間
    //!
    //! 重い計算を切り分けるための目安。デフォルトでは表示しない (ノイズになる)。
    use super::*;

    /// ja: :time を実行するたびに、結果に実行時間を添えるかどうかを切り替える
    #[story("A3")]
    #[test]
    fn time_を実行するたびに_結果に実行時間を添えるかどうかを切り替える() {
        let mut repl = Driver::new();
        assert!(repl.feed(&[":time"]).contains("on"));
        let out = repl.feed(&["1 + 1"]);
        assert!(out.contains('2'), "{out}");
        assert!(out.contains("s)"), "{out}");

        assert!(repl.feed(&[":time"]).contains("off"));
        assert!(!repl.feed(&["1 + 1"]).contains("s)"));
    }

    /// ja: :time に on か off を付けて実行すると、今の設定にかかわらず、実行時間の表示をその設定にする
    #[story("A3")]
    #[test]
    fn time_に_on_か_off_を付けて実行すると_今の設定にかかわらず_実行時間の表示をその設定にする() {
        let mut repl = Driver::new();
        repl.feed(&[":time on", ":time on"]);
        assert!(repl.repl.show_time());
        repl.feed(&[":time off", ":time off"]);
        assert!(!repl.repl.show_time());
    }
}

mod 型と_docstring {
    //! ja: 型と docstring
    use super::*;

    /// ja: :i に名前を渡すと、その型と docstring を表示する
    #[story("D2")]
    #[test]
    fn i_に名前を渡すと_その型と_docstring_を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[":i Nat.succ"]);
        assert!(out.contains("Nat.succ : Nat → Nat"), "{out}");
        assert!(out.contains("successor"), "{out}");
    }

    /// ja: :i に無い名前を渡すと、その名前が不明だと表示する
    #[story("D2")]
    #[test]
    fn i_に無い名前を渡すと_その名前が不明だと表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[":i Nat.nosuchThing"]);
        assert!(out.contains("不明: Nat.nosuchThing"), "{out}");
    }

    /// ja: open で開いた名前空間の名前を :i に短く渡すと、その名前の docstring を表示する
    #[story("D2")]
    #[test]
    fn open_で開いた名前空間の名前を_i_に短く渡すと_その名前の_docstring_を表示する() {
        let mut repl = Driver::new();
        repl.feed(&[
            "/-- 開いた名前空間の定数 -/\ndef Opened.shortName := 1",
            "open Opened",
        ]);
        let out = repl.feed(&[":i shortName"]);
        assert!(out.contains("開いた名前空間の定数"), "{out}");
    }
}

mod 型と定義の表示 {
    //! ja: 型と定義の表示
    use super::*;

    /// ja: :t か :type に式を渡すと、その式の型を表示する
    #[story("D2")]
    #[test]
    fn t_か_type_に式を渡すと_その式の型を表示する() {
        let mut repl = Driver::new();
        for cmd in [":t", ":type"] {
            assert!(repl.feed(&[&format!("{cmd} 1 + 1")]).contains("Nat"));
        }
    }

    /// ja: :p に定義の名前を渡すと、定義の本体を表示する
    #[story("D3")]
    #[test]
    fn p_に定義の名前を渡すと_定義の本体を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["def shown := 1 + 2"]);
        assert!(repl.feed(&[":p shown"]).contains("1 + 2"));
    }

    /// ja: 名前を渡さずに :p を実行すると、名前が必要だと表示する
    #[story("D3", "H1")]
    #[test]
    fn 名前を渡さずに_p_を実行すると_名前が必要だと表示する() {
        let mut repl = Driver::new();
        assert!(repl.feed(&[":p"]).contains(":p には名前が必要"));
    }

    /// ja: :p に無い名前を渡すと、エラーの位置を、渡した名前の 1 文字目として表示する
    #[story("D3")]
    #[test]
    fn p_に無い名前を渡すと_エラーの位置を_渡した名前の_1_文字目として表示する() {
        // エンジンには `#print ` を前に付けて送るので、エンジンが返す桁はその分だけ大きい。
        let mut repl = Driver::new();
        let out = repl.feed(&[":p noSuchName"]);
        assert!(out.contains("1:1  noSuchName"), "{out}");
    }
}

mod 外部サービスでの定理検索 {
    //! ja: 外部サービスでの定理検索
    //!
    //! :loogle は外部サービスに問い合わせるだけで、エンジンは一度も操作しない。
    use super::*;

    /// ja: パターンを渡さずに :loogle を実行すると、問い合わせずにパターンが必要だと表示する
    #[story("D4")]
    #[test]
    fn パターンを渡さずに_loogle_を実行すると_問い合わせずにパターンが必要だと表示する() {
        let mut repl = Driver::new();
        assert!(repl.feed(&[":loogle"]).contains("必要"));
        assert_eq!(repl.loogle_calls(), 0, "空の :loogle で問い合わせた");
    }

    /// ja: :loogle を実行すると、見つかった定理を表示し、環境を変えない
    #[story("D4")]
    #[test]
    fn loogle_を実行すると_見つかった定理を表示し_環境を変えない() {
        let mut repl = Driver::new();
        repl.feed(&["def beforeLoogle := 7"]);
        let env = repl.repl.eng().env();
        let hit = json!({
            "name": "Nat.add_comm",
            "type": " : ∀ (n m : Nat), n + m = m + n",
            "module": "Init",
        });
        repl.answer_loogle(Ok(json!({"count": 1, "hits": [hit]})));

        assert!(
            repl.feed(&[":loogle ?a + ?b = ?b + ?a"])
                .contains("Nat.add_comm")
        );
        // loogle が返すのは Mathlib の名前で、今の環境とは無関係。
        assert_eq!(repl.repl.eng().env(), env, ":loogle が環境を変えた");
        assert!(
            repl.feed(&["beforeLoogle"]).contains('7'),
            ":loogle が宣言を消した"
        );
    }

    /// ja: :loogle の問い合わせがタイムアウトすると、検索に失敗した理由を表示してセッションを続ける
    #[story("D4", "F4")]
    #[test]
    fn loogle_の問い合わせがタイムアウトすると_検索に失敗した理由を表示してセッションを続ける() {
        let mut repl = Driver::new();
        repl.answer_loogle(Err("timed out"));

        let out = repl.feed(&[":loogle Nat"]);
        assert!(out.contains("検索に失敗した"), "{out}");
        assert!(out.contains("timed out"), "{out}");
        assert!(
            repl.feed(&["1 + 1"]).contains('2'),
            "loogle の失敗のあと式を評価できない"
        );
    }
}

mod 書き出しの安全対策 {
    //! ja: 書き出しの安全対策
    //!
    //! :save は宣言を残す操作。そこで宣言を失わせない。
    use super::*;

    /// ja: すでにあるファイルに :save すると、すでにあると表示して上書きしない
    #[story("B3")]
    #[test]
    fn すでにあるファイルに_save_すると_すでにあると表示して上書きしない() {
        let mut repl = Driver::new();
        let path = file(&repl, "existing.lean", "-- 大事なもの\n");
        repl.feed(&["def x := 1"]);
        assert!(
            repl.feed(&[&format!(":save {path}")])
                .contains("すでにある")
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "-- 大事なもの\n"
        );
    }

    /// ja: リンク先の無いシンボリックリンクに :save すると、すでにあると表示してリンク先を作らない
    #[story("B3")]
    #[test]
    fn リンク先の無いシンボリックリンクに_save_すると_すでにあると表示してリンク先を作らない() {
        // `exists` はリンク先を見るので、リンク先が無いと「無い」と判定する。そのまま
        // 書くと、リンク先に新しいファイルができる。
        let mut repl = Driver::new();
        let target = repl.tmp().join("gone.lean");
        let link = repl.tmp().join("dangling.lean");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        repl.feed(&["def x := 1"]);
        let path = link.display().to_string();
        assert!(
            repl.feed(&[&format!(":save {path}")])
                .contains("すでにある")
        );
        assert!(!target.exists());
    }

    /// ja: leani が書き出したファイルにもう一度 :save すると、そのファイルを上書きする
    #[story("B3")]
    #[test]
    fn leani_が書き出したファイルにもう一度_save_すると_そのファイルを上書きする() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("mine.lean").display().to_string();
        repl.feed(&["def x := 1"]);
        repl.feed(&[&format!(":save {path}")]);
        repl.feed(&["def y := 2"]);
        assert!(repl.feed(&[&format!(":save {path}")]).contains(&path));
        assert!(
            std::fs::read_to_string(&path)
                .expect("read")
                .contains("def y := 2")
        );
    }

    /// ja: 無いディレクトリの中に :save すると、書き出せなかったと表示してセッションを続ける
    #[story("B3")]
    #[test]
    fn 無いディレクトリの中に_save_すると_書き出せなかったと表示してセッションを続ける() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("no/such/dir/x.lean").display().to_string();
        repl.feed(&["def x := 1"]);
        let out = repl.feed(&[&format!(":save {path}")]);
        assert!(out.contains("書き出せなかった"), "{out}");
        assert!(repl.feed(&["1 + 1"]).contains('2'));
    }
}

mod 再起動のあとで読み込み直せないとき {
    //! ja: 再起動のあとで読み込み直せないとき
    use super::*;

    /// ja: 読み込んだファイルを消してから :restart を実行すると、読み込み直せなかったと表示してその宣言を外す
    #[story("F1", "B4")]
    #[test]
    fn 読み込んだファイルを消してから_restart_を実行すると_読み込み直せなかったと表示してその宣言を外す()
     {
        // 外さないと、環境に無い宣言を :save が書き出す。
        let mut repl = Driver::new();
        let path = file(&repl, "gone.lean", "def fromFile := 7\n");
        repl.feed(&[&format!(":l {path}")]);
        std::fs::remove_file(&path).expect("unlink");

        let out = repl.feed(&[":restart"]);
        assert!(out.contains("読み込み直せなかった"), "{out}");
        assert!(repl.repl.eng().loaded().is_none());
        assert!(!repl.repl.eng().sources().join("\n").contains("fromFile"));
    }
}

mod init_の扱い {
    //! ja: init の扱い
    //!
    //! init は base の環境に含めるので、環境を作り直すと消えやすい。
    use super::*;

    /// ja: :restart を実行すると、init の宣言を残す
    #[story("F1", "G2")]
    #[test]
    fn restart_を実行すると_init_の宣言を残す() {
        let mut repl = Driver::new();
        init_with(&mut repl, "def fromInit := 99\n");

        assert!(repl.feed(&["fromInit"]).contains("99"));
        repl.feed(&[":restart"]);
        assert!(
            repl.feed(&["fromInit"]).contains("99"),
            ":restart で init が消えた"
        );
    }

    /// ja: :restart で init を送る前に再起動を中断すると、中断したと表示して init を残し、次の :restart で init の宣言を戻す
    #[story("F1", "G2")]
    #[test]
    fn restart_で_init_を送る前に再起動を中断すると_中断したと表示して_init_を残し_次の_restart_で_init_の宣言を戻す()
     {
        // init ファイルの内容に問題があるわけではないので、次の :restart で戻せる。
        let mut repl = Driver::new();
        init_with(&mut repl, "def fromInit := 99\n");
        let init_src = repl.repl.eng().init_src().expect("init_src").to_string();

        // init を送る前に中断する。Kill はプロセスを止めるので、止めずに失敗させられる
        // Interrupt を使う。
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if cmd(obj) == init_src => Hooked::Interrupt,
            _ => Hooked::Pass,
        });
        let out = repl.feed(&[":restart"]);
        // 再起動そのものを止めたので、宣言の再実行には進まない。
        assert!(out.contains("再起動を中断した"), "{out}");
        assert!(repl.repl.eng().init_src().is_some());

        repl.unhook();
        repl.feed(&[":restart"]);
        assert!(repl.feed(&["fromInit"]).contains("99"));
    }

    /// ja: :reset を実行すると、init の宣言を残す
    #[story("F2", "G2")]
    #[test]
    fn reset_を実行すると_init_の宣言を残す() {
        let mut repl = Driver::new();
        init_with(&mut repl, "def fromInit := 99\n");

        repl.feed(&[":reset"]);
        assert!(
            repl.feed(&["fromInit"]).contains("99"),
            ":reset で init が消えた"
        );
    }

    /// ja: init で名前空間を open すると、入力した式でその名前空間の短い名前を評価する
    #[story("G2")]
    #[test]
    fn init_で名前空間を_open_すると_入力した式でその名前空間の短い名前を評価する() {
        let mut repl = Driver::new();
        init_with(&mut repl, "open Nat\n");

        assert!(repl.feed(&["succ 1"]).contains('2'));
    }

    /// ja: :reset を実行すると、init に書いた open を残す
    #[story("F2", "G2")]
    #[test]
    fn reset_を実行すると_init_に書いた_open_を残す() {
        let mut repl = Driver::new();
        init_with(&mut repl, "open Nat\n");

        repl.feed(&[":reset"]);
        assert!(repl.feed(&["succ 1"]).contains('2'));
    }

    /// ja: エラーのある init を読み込むと、エラーがあると表示して環境を変えない
    #[story("G2", "G4")]
    #[test]
    fn エラーのある_init_を読み込むと_エラーがあると表示して環境を変えない() {
        let mut repl = Driver::new();
        let base = repl.repl.eng().base();
        let out = init_with(&mut repl, "def bad : Nat := \"x\"\n");
        let _ = out;
        let out = repl.feed_with("apply_init", |r| r.apply_init());
        assert!(out.contains("にエラーがある"), "{out}");
        assert_eq!(repl.repl.eng().base(), base);
        assert!(repl.repl.eng().init_src().is_none());
    }

    /// ja: init にディレクトリを指定して読み込むと、読めないと表示する
    #[story("G2", "G4")]
    #[test]
    fn init_にディレクトリを指定して読み込むと_読めないと表示する() {
        let mut repl = Driver::new();
        let dir = repl.tmp().display().to_string(); // ディレクトリ
        repl.repl.set_init(&dir);
        let out = repl.feed_with("apply_init", |r| r.apply_init());
        assert!(out.contains("が読めない"), "{out}");
    }

    /// ja: import だけの init を読み込むと、何も表示せず環境を変えない
    #[story("G2")]
    #[test]
    fn import_だけの_init_を読み込むと_何も表示せず環境を変えない() {
        let mut repl = Driver::new();
        let path = file(&repl, "init.lean", "import Lean\n");
        repl.repl.set_init(&path);
        let env = repl.repl.eng().env();
        let out = repl.feed_with("apply_init", |r| r.apply_init());
        assert_eq!(out, "");
        assert_eq!(repl.repl.eng().env(), env);
    }
}

mod 書き出しに含める宣言 {
    //! ja: 書き出しに含める宣言
    //!
    //! log だけ書き出すと、読み込み直したファイルが元の環境と違うものになる。
    use super::*;

    /// ja: :save を実行すると、init、読み込んだファイル、入力した宣言をすべて書き出す
    #[story("B3", "G2")]
    #[test]
    fn save_を実行すると_init_読み込んだファイル_入力した宣言をすべて書き出す() {
        let mut repl = Driver::new();
        let loaded = file(&repl, "loaded.lean", "def fromFile := 2\n");
        let out = repl.tmp().join("all.lean").display().to_string();

        init_with(&mut repl, "def fromInit := 1\n");
        repl.feed(&[&format!(":l {loaded}")]);
        repl.feed(&["def typed := 3"]);
        repl.feed(&[&format!(":save {out}")]);

        let text = std::fs::read_to_string(&out).expect("read");
        for name in ["fromInit", "fromFile", "typed"] {
            assert!(text.contains(name), "{name} が書き出されていない:\n{text}");
        }

        repl.feed(&[":reset"]);
        repl.feed(&[&format!(":l {out}")]);
        assert!(repl.feed(&["fromInit"]).contains('1'));
        assert!(repl.feed(&["fromFile"]).contains('2'));
        assert!(repl.feed(&["typed"]).contains('3'));
    }

    /// ja: #eval と #check を実行してから :save を実行すると、入力した宣言だけを書き出す
    #[story("B3")]
    #[test]
    fn eval_と_check_を実行してから_save_を実行すると_入力した宣言だけを書き出す() {
        let mut repl = Driver::new();
        let out = repl.tmp().join("queries.lean").display().to_string();
        repl.feed(&["def typed := 3"]);
        repl.feed(&["#eval typed"]);
        repl.feed(&["#check typed"]);
        repl.feed(&[&format!(":save {out}")]);

        let text = std::fs::read_to_string(&out).expect("read");
        assert!(text.contains("def typed := 3"), "宣言が無い:\n{text}");
        assert!(!text.contains('#'), "#eval か #check がある:\n{text}");
    }
}

mod 書き直しをやめたとき {
    //! ja: 書き直しをやめたとき
    //!
    //! 前の宣言の続きを書き始めた時点で、直前の宣言は取り消されている。
    use super::*;

    /// ja: 宣言の続きを入力している途中で Ctrl-C を押すと、元の宣言を戻す
    #[story("C2")]
    #[test]
    fn 宣言の続きを入力している途中で_ctrl_c_を押すと_元の宣言を戻す() {
        let mut repl = Driver::new();
        repl.feed(&["def three := 1"]);
        repl.feed(&["  + 2"]); // 前の宣言の続きを書く (宣言は取り消されている)
        repl.feed_with("discard", Repl::discard); // Ctrl-C

        assert!(
            repl.feed(&["three"]).contains('1'),
            "取り消した宣言が戻っていない"
        );
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: 宣言の続きを空行で確定したあとに Ctrl-C を押すと、書き直した宣言を残す
    #[story("C2")]
    #[test]
    fn 宣言の続きを空行で確定したあとに_ctrl_c_を押すと_書き直した宣言を残す() {
        let mut repl = Driver::new();
        repl.feed(&["def three := 1"]);
        repl.block(&["  + 2"]);
        repl.feed_with("discard", Repl::discard);
        assert!(
            repl.feed(&["three"]).contains('3'),
            "確定した書き直しが巻き戻された"
        );
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: タクティクの続きを入力している途中で Ctrl-C を押すと、直前のタクティクを戻す
    #[story("C2", "E1")]
    #[test]
    fn タクティクの続きを入力している途中で_ctrl_c_を押すと_直前のタクティクを戻す() {
        let mut repl = Driver::new();
        repl.feed(&["theorem keepTac : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        repl.feed(&["constructor"]);
        repl.feed(&["  <;> rfl"]); // 前のタクティクの続きを書く (タクティクは取り消されている)
        repl.feed_with("discard", Repl::discard); // Ctrl-C

        assert!(
            !repl.feed(&[":goals"]).contains('∧'),
            "取り消したタクティクが戻っていない"
        );
        assert!(repl.feed(&[":script"]).contains("constructor"));
    }

    /// ja: タクティクの続きで証明が終わったあとに Ctrl-C を押すと、完成した証明を残す
    #[story("C2", "E1")]
    #[test]
    fn タクティクの続きで証明が終わったあとに_ctrl_c_を押すと_完成した証明を残す() {
        let mut repl = Driver::new();
        repl.feed(&["theorem doneTac : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        repl.feed(&["constructor"]);
        assert!(repl.block(&["  <;> rfl"]).contains("証明完了"));
        repl.feed_with("discard", Repl::discard);

        assert!(
            repl.feed(&[":goals"]).contains("証明モードではない"),
            "確定した書き直しが巻き戻された"
        );
        let decl = repl.declarations().pop().expect("宣言が無い");
        assert!(!decl.contains("sorry"), "{decl}");
    }

    /// ja: sorry を含む宣言の続きを入力している途中で Ctrl-C を押すと、:prove でその sorry のゴールを表示する
    #[story("C2", "E1")]
    #[test]
    fn sorry_を含む宣言の続きを入力している途中で_ctrl_c_を押すと_prove_でその_sorry_のゴールを表示する()
     {
        let mut repl = Driver::new();
        repl.feed(&["def withSorry : Nat := sorry"]);
        // 続きを書いているあいだは宣言が取り消されているので、保留した sorry も
        // 今の環境のものではない (Driver が 1 行ごとに確かめる)。
        repl.feed(&["  + 1"]);
        repl.feed_with("discard", Repl::discard); // Ctrl-C

        assert!(
            repl.feed(&[":prove"]).contains('⊢'),
            "取り消した宣言の sorry が戻っていない"
        );
    }
}

mod 読み込みの中断 {
    //! ja: 読み込みの中断
    use super::*;

    /// ja: ファイルの読み込みを中断すると、読み込む前の環境と宣言を残す
    #[story("A4", "F1")]
    #[test]
    fn ファイルの読み込みを中断すると_読み込む前の環境と宣言を残す() {
        let mut repl = Driver::new();
        repl.feed(&["def before := 5"]);
        let path = repl.tmp().join("any.lean").display().to_string();
        let keep = (
            repl.repl.eng().env(),
            repl.repl.eng().stack().to_vec(),
            repl.repl.eng().log().to_vec(),
        );

        interrupt_after_write(&mut repl, |o| cmd(o).contains("loaded"));
        let r = repl
            .repl
            .eng_mut()
            .load_file(&path, Some("def loaded := 1\n"));
        assert!(matches!(r, Err(EngineFault::Interrupted)), "{r:?}");
        let eng = repl.repl.eng();
        assert_eq!((eng.env(), eng.stack().to_vec(), eng.log().to_vec()), keep);

        repl.unhook();
        assert!(repl.feed(&["before"]).contains('5'));
    }

    /// ja: :l で init を適用し直す途中で中断すると、ファイルを読み込まずに前の宣言を残す
    #[story("A4", "F1", "G2")]
    #[test]
    fn l_で_init_を適用し直す途中で中断すると_ファイルを読み込まずに前の宣言を残す() {
        // ファイルの読み込みは終わっていても、init を戻せていない環境は使わせない。
        // 「中断した」と表示したのに読み込んだままにすると、表示と状態が食い違い、
        // それまでの宣言も表示なしに消える。
        let mut repl = Driver::new();
        init_with(&mut repl, "def fromInit := 99\n");
        let init_src = repl.repl.eng().init_src().expect("init_src").to_string();
        repl.feed(&["def before := 5"]);
        let path = file(&repl, "loaded.lean", "def loaded := 1\n");

        let hit = interrupt_after_write(&mut repl, move |o| cmd(o) == init_src);
        repl.feed(&[&format!(":l {path}")]);
        assert!(hit.load(SeqCst), "init の再適用を止めていない");
        repl.unhook();

        assert_eq!(repl.repl.eng().loaded(), None);
        assert_eq!(repl.declarations(), ["def before := 5"]);
        assert!(repl.feed(&["before"]).contains('5'));
    }
}

mod 履歴の書き出し {
    //! ja: 履歴の書き出し
    //!
    //! 履歴は確定した入力を 1 件として、そのつど追記する。ファイル全体を書き直さないので、
    //! 読めない形式のファイルがあっても消さない。
    use super::*;
    use leani::history::BlockHistory;

    /// ja: 読めない形式の履歴ファイルに入力を記録すると、前の内容を残す
    #[story("F3")]
    #[test]
    fn 読めない形式の履歴ファイルに入力を記録すると_前の内容を残す() {
        // readline や libedit の履歴を引き継いだ環境ではこの形式になる。読み込むときは
        // 無視されるが、書き込みは追記なので前の履歴は残る。
        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join("gnu-history");
        std::fs::write(&hist, "1 + 1\n2 + 2\n").expect("write");

        BlockHistory::new(&hist).record("3 + 3");
        let text = std::fs::read_to_string(&hist).expect("read");
        assert!(text.starts_with("1 + 1\n2 + 2\n"), "前の履歴が消えた");
    }

    /// ja: 複数行の入力を記録すると、読み込んだときに 1 件として返す
    #[story("C3", "F3")]
    #[test]
    fn 複数行の入力を記録すると_読み込んだときに_1_件として返す() {
        let dir = tempfile::tempdir().expect("tempdir");
        let history = BlockHistory::new(dir.path().join("history"));
        history.record("def f : Nat -> Nat\n  | 0 => 1");
        assert_eq!(history.load(), ["def f : Nat -> Nat\n  | 0 => 1"]);
    }

    /// ja: leani を起動すると、標準入力が端末のときだけ履歴を使う
    #[story("F3")]
    #[test]
    fn leani_を起動すると_標準入力が端末のときだけ履歴を使う() {
        // echo … | leani を端末で実行したとき。stdout は端末だが、パイプから読んだ
        // 入力を履歴に残さない。
        let has_history = |stdin_tty: bool| {
            let mut sb = sandbox();
            sb.ctx.tty = true;
            sb.ctx.stdin_tty = stdin_tty;
            let table = load_config(&sb.ctx.config).expect("config");
            let cfg = resolve(&sb.ctx, None, None, &[], &table).expect("resolve");
            let mut repl = Repl::new(
                &sb.ctx,
                cfg,
                None,
                Box::new(Sink::default()),
                Box::new(FakeSearch::default()),
            )
            .expect("起動できない");
            let got = repl.history().is_some();
            repl.close();
            got
        };
        assert!(has_history(true));
        assert!(!has_history(false));
    }
}

mod 履歴から呼び出した入力 {
    //! ja: 履歴から呼び出した入力
    //!
    //! 履歴から呼び出した複数行は、改行を含む 1 行として `Repl::feed_line` に渡される。
    use super::*;

    /// ja: 完結したブロックで Enter を押すと、空行を待たずに実行する
    #[story("C3")]
    #[test]
    fn 完結したブロックで_enter_を押すと_空行を待たずに実行する() {
        let mut repl = Driver::new();
        repl.feed_with("feed_line", |r| {
            r.feed_line("def recalled : Nat -> Nat\n  | 0 => 1\n  | _ => 2");
        });
        assert!(
            repl.declarations()
                .last()
                .expect("宣言")
                .contains("def recalled")
        );
        assert!(repl.repl.buf().is_empty());
    }

    /// ja: 入力途中のブロックで Enter を押すと、送らずに続きの行を待つ
    #[story("C3")]
    #[test]
    fn 入力途中のブロックで_enter_を押すと_送らずに続きの行を待つ() {
        // Ctrl-C で捨てた入力も、途中のまま履歴に残る。呼び出してすぐに送ると
        // unexpected end of input のエラーになる。
        let mut repl = Driver::new();
        repl.feed_with("feed_line", |r| {
            r.feed_line("#eval do\n  let x := 1\n  for i in [1, 2] do");
        });
        // 送っていなければ、入力はバッファに残っている。
        assert!(!repl.repl.buf().is_empty());
        let out = repl.feed(&["    IO.println (x + i)", ""]);
        assert!(out.contains("2\n3"), "{out}");
    }
}

mod replay_で再実行できなかったもの {
    //! ja: replay で再実行できなかったもの
    //!
    //! 何も表示せずに消えると、ユーザーが気付く場所が無い。
    use super::*;

    /// ja: 読み込んだファイルにエラーを入れて :restart を実行すると、読み込み直せなかったことと消えた宣言を表示する
    #[story("F1", "B4")]
    #[test]
    fn 読み込んだファイルにエラーを入れて_restart_を実行すると_読み込み直せなかったことと消えた宣言を表示する()
     {
        let mut repl = Driver::new();
        let path = file(&repl, "lib.lean", "def libA := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&["def usesA := libA + 1"]);

        std::fs::write(&path, "def libA := (10 : Nat) +\n").expect("write"); // 直せない形に書き換える
        let out = repl.feed(&[":restart"]);

        assert!(out.contains("読み込み直せなかった"), "{out}");
        assert!(out.contains("def usesA"), "{out}");
        // env に無いものを sources() が並べ続けると、:save したファイルが
        // :l で「すでに宣言されている」というエラーになる。
        assert!(
            repl.repl.eng().sources().is_empty(),
            "{:?}",
            repl.repl.eng().sources()
        );
    }
}

mod 書き出したファイルのヘッダ {
    //! ja: 書き出したファイルのヘッダ
    use super::*;

    /// ja: :save を実行すると、ファイルの先頭に import Lean を書く
    #[story("B3")]
    #[test]
    fn save_を実行すると_ファイルの先頭に_import_lean_を書く() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("out.lean").display().to_string();
        repl.feed(&["def savedOne := Lean.versionString"]);
        repl.feed(&[&format!(":save {path}")]);

        // :l は読み込むときに import Lean を足すので、:l では問題が見つからない。
        // lean に直接渡したときだけ Lean.versionString が見つからなくなる。
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with("import Lean\n"), "{text}");
    }
}

mod init_と読み込みが混ざるとき {
    //! ja: init と読み込みが混ざるとき
    use super::*;

    /// ja: :l でファイルを読み込むと、ファイルのあとに init の宣言を追加し直す
    #[story("G2", "B3")]
    #[test]
    fn l_でファイルを読み込むと_ファイルのあとに_init_の宣言を追加し直す() {
        let mut repl = Driver::new();
        init_with(&mut repl, "def fromInit := 1\n");

        let lib = file(&repl, "lib.lean", "def fromFile := 2\n");
        repl.feed(&[&format!(":l {lib}")]);
        repl.feed(&["def fromRepl := 3"]);

        // :l は環境を作り直す。init を追加し直さないと、env には無いものを
        // sources() が並べ続ける。並べる順も実行した順でないとエラーになる。
        assert_eq!(
            repl.repl.eng().sources(),
            [
                "def fromFile := 2".to_string(),
                init_block("def fromInit := 1"),
                "def fromRepl := 3".to_string()
            ]
        );
        assert!(
            repl.feed(&["#eval fromInit + fromFile + fromRepl"])
                .contains('6')
        );
    }

    /// init を使って宣言を 1 つ入力し、`:save` で書き出したファイルのパスを返す。
    fn saved_with_init(repl: &mut Driver) -> String {
        let out = repl.tmp().join("saved.lean").display().to_string();
        init_with(repl, "def fromInit := 1\n");
        repl.feed(&["def typed := fromInit + 2"]);
        repl.feed(&[&format!(":save {out}")]);
        out
    }

    /// ja: init を使っているときに :save したファイルを :l で読み込むと、エラーを表示せずに、書き出した宣言を戻す
    #[story("B3", "G2")]
    #[test]
    fn init_を使っているときに_save_したファイルを_l_で読み込むと_エラーを表示せずに_書き出した宣言を戻す()
     {
        let mut repl = Driver::new();
        let saved = saved_with_init(&mut repl);

        repl.feed(&[":reset"]);
        let out = repl.feed(&[&format!(":l {saved}")]);
        assert!(!out.contains("エラー"), "{out}");
        assert!(repl.feed(&["typed"]).contains('3'));
    }

    /// ja: init を使っているときに :save したファイルを :l で読み込んでから別のファイルを :l すると、init の宣言を追加し直す
    #[story("B3", "G2")]
    #[test]
    fn init_を使っているときに_save_したファイルを_l_で読み込んでから別のファイルを_l_すると_init_の宣言を追加し直す()
     {
        let mut repl = Driver::new();
        let saved = saved_with_init(&mut repl);
        let lib = file(&repl, "lib.lean", "def fromFile := 2\n");

        repl.feed(&[&format!(":l {saved}")]);
        repl.feed(&[&format!(":l {lib}")]);
        assert!(repl.feed(&["#eval fromInit + fromFile"]).contains('3'));
    }

    /// ja: init を使っているときに :save したファイルを :l で読み込んでから :save すると、init の宣言を 1 回だけ書き出す
    #[story("B3", "G2")]
    #[test]
    fn init_を使っているときに_save_したファイルを_l_で読み込んでから_save_すると_init_の宣言を_1_回だけ書き出す()
     {
        let mut repl = Driver::new();
        let saved = saved_with_init(&mut repl);
        let again = repl.tmp().join("again.lean").display().to_string();

        repl.feed(&[&format!(":l {saved}")]);
        repl.feed(&[&format!(":save {again}")]);
        let text = std::fs::read_to_string(&again).expect("read");
        assert_eq!(text.matches("def fromInit").count(), 1, "{text}");
    }

    /// ja: init を使っているときに :save すると、init の宣言を数えずに、書き出した宣言の件数を表示する
    #[story("B3", "G2")]
    #[test]
    fn init_を使っているときに_save_すると_init_の宣言を数えずに_書き出した宣言の件数を表示する() {
        let mut repl = Driver::new();
        let out = repl.tmp().join("count.lean").display().to_string();
        init_with(&mut repl, "def fromInit := 1\n");
        repl.feed(&["def typed := fromInit + 2"]);

        let said = repl.feed(&[&format!(":save {out}")]);
        assert!(said.contains("宣言 1 件"), "{said}");
    }
}

mod 宣言の取り消し {
    //! ja: 宣言の取り消し
    use super::*;

    /// ja: :undo n を実行すると、最後の n 件の宣言を取り消す
    #[story("F2")]
    #[test]
    fn undo_n_を実行すると_最後の_n_件の宣言を取り消す() {
        let mut repl = Driver::new();
        repl.feed(&["def u1 := 1"]);
        repl.feed(&["def u2 := 2"]);
        repl.feed(&["def u3 := 3"]);
        repl.feed(&[":undo 2"]);
        assert_eq!(repl.declarations(), ["def u1 := 1"]);
        assert!(repl.feed(&["u1"]).contains('1'));
    }

    /// ja: 宣言の数より大きい n で :undo n を実行すると、すべての宣言を取り消す
    #[story("F2")]
    #[test]
    fn 宣言の数より大きい_n_で_undo_n_を実行すると_すべての宣言を取り消す() {
        // n 回まわすと、n が大きいときに終わらない。
        let mut repl = Driver::new();
        repl.feed(&["def u1 := 1"]);
        repl.feed(&[&format!(":undo {}", usize::MAX)]);
        assert!(repl.declarations().is_empty());
    }

    /// ja: #eval を実行してから :undo を実行すると、#eval の前の宣言を取り消す
    #[story("F2")]
    #[test]
    fn eval_を実行してから_undo_を実行すると_eval_の前の宣言を取り消す() {
        let mut repl = Driver::new();
        repl.feed(&["def u1 := 1"]);
        repl.feed(&["def u2 := 2"]);
        repl.feed(&["#eval u2"]);
        repl.feed(&[":undo"]);
        assert_eq!(repl.declarations(), ["def u1 := 1"]);
    }
}

mod 取り消した宣言とエンジンの世代 {
    //! ja: 取り消した宣言とエンジンの世代
    //!
    //! 取り消した宣言の中身は env id を持つ。再起動したエンジンにその id は無い。
    use super::*;

    /// ja: 書き直しの途中で :restart を実行してから書き直しをやめると、取り消した宣言を戻す
    #[story("F1", "C2")]
    #[test]
    fn 書き直しの途中で_restart_を実行してから書き直しをやめると_取り消した宣言を戻す() {
        let mut repl = Driver::new();
        repl.feed(&["def held := 1"]);
        // 前の宣言を書き直している途中
        let undone = repl.repl.eng_mut().pop_decl();
        repl.repl.set_undone(undone);
        repl.feed(&[":restart"]);

        repl.feed_with("restore_undone", Repl::restore_undone); // 書き直さずにやめた
        // 無効になった env id を設定すると repl は "Unknown environment." しか返さず、
        // 何を入力しても反応しない端末になる。テキストから再実行する。
        assert!(repl.feed(&["#eval held + 1"]).contains('2'));
    }

    /// ja: 書き直し中にエンジンが異常終了してからやめると、前の宣言に sorry があっても :prove は sorry が無いと表示する
    #[story("C2", "E1", "F1")]
    #[test]
    fn 書き直し中にエンジンが異常終了してからやめると_前の宣言に_sorry_があっても_prove_は_sorry_が無いと表示する()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem s1 : True := by sorry", "def other := 1"]);

        // other の続きを書き始めると other は取り消され、完結判定の途中で
        // エンジンが終了する。再起動の replay で s1 の sorry を保留し直す。
        die_once(&mut repl, |o| o.get("cmd").is_some());
        repl.feed(&["  + 1"]);
        repl.unhook();
        // Ctrl-C で other をテキストから再実行する。直前の宣言は other なので、
        // s1 の sorry を保留したままにすると、:prove が other の環境で s1 の
        // 証明を始める。
        repl.feed_with("discard", Repl::discard);

        assert!(repl.feed(&[":prove"]).contains("sorry が無い"));
        assert!(repl.feed(&["other"]).contains('1'));
    }

    /// ja: エンジンが無効な env id を持つときに宣言を入力すると、環境のエラーと :restart を表示する
    #[story("F1")]
    #[test]
    fn エンジンが無効な_env_id_を持つときに宣言を入力すると_環境のエラーと_restart_を表示する() {
        let mut repl = Driver::new();
        repl.repl.eng_mut().set_env(Some(987_654)); // 無効になった世代の env id を持つ状態
        let out = repl.feed(&["def afterGhost := 1"]);

        assert!(out.to_lowercase().contains("environment"), "{out}");
        assert!(out.contains(":restart"), "{out}");
    }
}

mod 環境に無い宣言の扱い {
    //! ja: 環境に無い宣言の扱い
    //!
    //! replay でエラーになった宣言と実行できなかった宣言は env に無い。テキストは保留
    //! しておくが、そのまま書き出すとエラーになるファイルができる。
    use super::*;

    /// ja: 依存先が消えたあとで :restart すると、再実行に失敗した宣言を表示して保留にする
    #[story("F1")]
    #[test]
    fn 依存先が消えたあとで_restart_すると_再実行に失敗した宣言を表示して保留にする() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib2.lean", "def libB := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&["def usesB := libB + 1"]);

        std::fs::write(&path, "def other := 1\n").expect("write"); // libB を消す
        let out = repl.feed(&[":restart"]);

        assert!(
            out.contains("再実行に失敗した宣言: def usesB := libB + 1"),
            "{out}"
        );
        assert_eq!(repl.repl.eng().unplayed(), ["def usesB := libB + 1"]);
    }

    /// ja: :restart で宣言の再実行に失敗すると、失敗した宣言とそのあとの宣言を元の順番のまま保留にする
    #[story("F1")]
    #[test]
    fn restart_で宣言の再実行に失敗すると_失敗した宣言とそのあとの宣言を元の順番のまま保留にする() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib5.lean", "def libE := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&[
            "namespace Foo",
            "def x := libE + 1",
            "end Foo",
            "def y := 2",
        ]);

        std::fs::write(&path, "def other := 1\n").expect("write"); // libE を消す
        let out = repl.feed(&[":restart"]);

        assert!(out.contains("再実行に失敗した宣言: def x"), "{out}");
        assert!(out.contains("再実行しなかった宣言: 2 件"), "{out}");
        // 失敗した宣言だけを保留にして続けると、次の :restart で def x が end Foo の
        // あとに実行され、Foo.x ではなく x になる。
        assert_eq!(
            repl.repl.eng().unplayed(),
            ["def x := libE + 1", "end Foo", "def y := 2"]
        );
    }

    /// ja: 再実行に失敗した原因を直して :restart を実行すると、namespace Foo の中で書いた宣言 x を Foo.x として戻す
    #[story("F1")]
    #[test]
    fn 再実行に失敗した原因を直して_restart_を実行すると_namespace_foo_の中で書いた宣言_x_を_foo_x_として戻す()
     {
        let mut repl = Driver::new();
        let path = file(&repl, "lib6.lean", "def libF := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&[
            "namespace Foo",
            "def x := libF + 1",
            "end Foo",
            "def y := 2",
        ]);
        std::fs::write(&path, "def other := 1\n").expect("write");
        repl.feed(&[":restart"]);

        std::fs::write(&path, "def libF := 10\n").expect("write"); // 元に戻す
        repl.feed(&[":restart"]);

        assert!(repl.feed(&["#check Foo.x"]).contains("Foo.x : Nat"));
        assert!(repl.feed(&["#check y"]).contains("y : Nat"));
        assert!(repl.repl.eng().unplayed().is_empty());
    }

    /// ja: :save すると、保留にした宣言をコメントとして書き出す
    #[story("B3", "F1")]
    #[test]
    fn save_すると_保留にした宣言をコメントとして書き出す() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib3.lean", "def libC := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&["def usesC := libC + 1"]);
        std::fs::write(&path, "def other := 1\n").expect("write");
        repl.feed(&[":restart"]);

        let out_path = repl.tmp().join("orphan.lean").display().to_string();
        repl.feed(&[&format!(":save {out_path}")]);
        let text = std::fs::read_to_string(&out_path).expect("read");

        // 保留した宣言を書き出さないと、:save は成功を報告したのに入力した宣言が消える。
        // そのまま書くと lean でエラーになる。
        assert!(text.contains("-- def usesC := libC + 1"), "{text}");
        assert!(text.contains("def other := 1"), "{text}");
    }

    /// ja: :reset すると、保留にした宣言を捨てたと表示し、そのあとの :restart で再実行しない
    #[story("F2")]
    #[test]
    fn reset_すると_保留にした宣言を捨てたと表示し_そのあとの_restart_で再実行しない() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib4.lean", "def libD := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        repl.feed(&["def usesD := libD + 1"]);
        std::fs::write(&path, "def other := 1\n").expect("write");
        repl.feed(&[":restart"]);

        let out = repl.feed(&[":reset"]);
        assert!(out.contains("捨てた"), "{out}");
        assert!(repl.repl.eng().unplayed().is_empty());

        // 残すと、:reset で消したはずの宣言が次の :restart で戻ってくる。libD を
        // ファイルに戻しておく。戻さないと、保留が残っていても usesD の再実行は失敗し、
        // 下の assert は何も確かめない。
        std::fs::write(&path, "def libD := 10\n").expect("write");
        repl.feed(&[":restart"]);
        assert!(repl.feed(&["#check libD"]).contains("libD : Nat"));
        assert!(!repl.feed(&["#check @usesD"]).contains("usesD : Nat"));
    }

    /// ja: 保留した宣言が無いときに :reset すると、戻した env を表示し、捨てた宣言の件数を表示しない
    #[story("F2")]
    #[test]
    fn 保留した宣言が無いときに_reset_すると_戻した_env_を表示し_捨てた宣言の件数を表示しない() {
        let mut repl = Driver::new();
        repl.feed(&["def x := 1"]);

        let out = repl.feed(&[":reset"]);
        assert!(out.contains("に戻した"), "{out}");
        assert!(!out.contains("捨てた"), "{out}");
    }
}

mod 読み込んだファイルの_import {
    //! ja: 読み込んだファイルの import
    use super::*;

    /// ja: :save すると、その import を書き出したファイルのヘッダに書く
    #[story("B3", "B4")]
    #[test]
    fn save_すると_その_import_を書き出したファイルのヘッダに書く() {
        let mut repl = Driver::new();
        let src = file(
            &repl,
            "withimport.lean",
            "import Lean.Elab.Frontend\n\ndef needsFrontend := 1\n",
        );
        repl.feed(&[&format!(":l {src}")]);

        let out_path = repl.tmp().join("kept.lean").display().to_string();
        repl.feed(&[&format!(":save {out_path}")]);
        let text = std::fs::read_to_string(&out_path).expect("read");
        let head = text.split("\n\n").next().unwrap_or("");

        // import を書き戻さないと、:save は成功を報告するのにそのファイルは :l でも
        // lean でもエラーになる (Unknown identifier が並ぶ)。
        assert!(head.contains("import Lean.Elab.Frontend"), "{head}");
        assert!(head.contains("import Lean\n"), "{head}");
    }

    /// ja: :restart でファイルを読み込み直せなかったあとに :save すると、そのファイルの import を書かない
    #[story("B3", "F1")]
    #[test]
    fn restart_でファイルを読み込み直せなかったあとに_save_すると_そのファイルの_import_を書かない()
    {
        let mut repl = Driver::new();
        let src = file(
            &repl,
            "gone.lean",
            "import Lean.Elab.Frontend\n\ndef fromGone := 1\n",
        );
        repl.feed(&[&format!(":l {src}")]);
        std::fs::remove_file(&src).expect("remove");
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("読み込み直せなかった"), "{out}");

        repl.feed(&["def afterRestart := 2"]);
        let out_path = repl.tmp().join("after.lean").display().to_string();
        repl.feed(&[&format!(":save {out_path}")]);
        let text = std::fs::read_to_string(&out_path).expect("read");
        // ファイルの中身はもう環境に無いので、その import だけを書き出す理由も無い。
        assert!(!text.contains("Lean.Elab.Frontend"), "{text}");
    }
}

mod module_のファイル {
    //! ja: module のファイル
    //!
    //! Lean の module system のファイル。`module` の行は import より前に書く決まりで、
    //! module から module でないファイルは import できない。
    use super::*;

    /// `public import Lean` が無いと、`elab` を書いたファイルは
    /// "imported privately" で失敗する。
    const SRC: &str = "module\n\npublic import Lean\n\n\
        open Lean Elab Command in\n\
        elab \"#hello\" : command => logInfo \"hello\"\n\n\
        public def five := 5\n";

    /// ja: :l すると宣言を読み込み、:save すると module の行で始まるファイルを書き出す
    #[story("B4")]
    #[test]
    fn l_すると宣言を読み込み_save_すると_module_の行で始まるファイルを書き出す() {
        let mut repl = Driver::new();
        let src = file(&repl, "Mod.lean", SRC);
        let out = repl.feed(&[&format!(":l {src}")]);
        assert!(!out.contains("読み込めなかった"), "{out}");
        assert!(repl.feed(&["five"]).contains('5'));

        // :save したファイルも module のままで、もう一度 :l できる。
        let saved = repl.tmp().join("Saved.lean").display().to_string();
        repl.feed(&[&format!(":save {saved}")]);
        let text = std::fs::read_to_string(&saved).expect("read");
        assert!(text.starts_with("module\n"), "{text}");
        let out = repl.feed(&[&format!(":l {saved}")]);
        assert!(!out.contains("読み込めなかった"), "{out}\n{text}");
        assert!(repl.feed(&["five"]).contains('5'));
    }

    /// ja: 設定に import のある環境で :l すると、設定の import の代わりに public import Lean を足す
    #[story("B4")]
    #[test]
    fn 設定に_import_のある環境で_l_すると_設定の_import_の代わりに_public_import_lean_を足す() {
        // 既定の core は設定の import が空なので、wide に切り替えてから確かめる。
        // wide の import (Lean.Elab.Frontend) は module なので、読み込めるかどうか
        // では確かめられない。送ったリクエストを見る。
        let mut repl = Driver::new();
        repl.feed(&[":env wide"]);
        let src = file(&repl, "Plain.lean", "module\n\npublic def m := 1\n");
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        repl.hook(move |stage| {
            if let Stage::Before(obj) = stage
                && fresh(obj)
            {
                log.lock().expect("lock").push(cmd(obj).to_string());
            }
            Hooked::Pass
        });
        repl.feed(&[&format!(":l {src}")]);
        repl.unhook();
        let sent = sent.lock().expect("lock");
        let load = sent
            .iter()
            .find(|c| c.contains("public def m"))
            .expect(":l のリクエストが無い");
        assert!(load.starts_with("module\npublic import Lean\n"), "{load}");
        assert!(!load.contains("Lean.Elab.Frontend"), "{load}");
    }
}

mod コメントに書いた_import {
    //! ja: コメントに書いた import
    use super::*;

    /// ja: :save すると、その import を書かずに、:l で読み込めるファイルを書き出す
    #[story("B3", "B4")]
    #[test]
    fn save_すると_その_import_を書かずに_l_で読み込めるファイルを書き出す() {
        let mut repl = Driver::new();
        let lib = file(
            &repl,
            "doc.lean",
            "/-\nimport Nope.NotAModule\n-/\ndef documented := 1\n",
        );
        repl.feed(&[&format!(":l {lib}")]);

        let out_path = repl.tmp().join("doc-out.lean").display().to_string();
        repl.feed(&[&format!(":save {out_path}")]);
        let text = std::fs::read_to_string(&out_path).expect("read");
        let head = text.split("\n\n").next().unwrap_or("");

        // ヘッダに書くと repl はヘッダ全体を捨てて起動するので、:l でも lean でも
        // エラーになるファイルができる。それでも :save は成功を報告する。
        assert!(head.contains("import Lean"), "{head}");
        assert!(!head.contains("NotAModule"), "{head}");
        assert!(
            !repl
                .feed(&[&format!(":l {out_path}")])
                .contains("読み込めなかった")
        );
    }
}

mod 元になる環境を失ったとき {
    //! ja: 元になる環境を失ったとき
    //!
    //! boot が失敗すると環境がどこにも無い。この状態で操作を受け付けても、事実と違う報告を
    //! せず、入力したテキストを失わないことだけは守る (原因を直せば :restart で戻る)。
    use super::*;

    /// boot が失敗するエンジンにする。保留に宣言 1 件を残す。
    ///
    /// boot のリクエスト (env を付けない) にエラーの応答を返す。プロセスは動いたままなので、
    /// 差し込み口を外せば次の `:restart` で戻る。
    fn no_env(repl: &mut Driver) {
        repl.feed(&["def held := 1"]);
        repl.hook(|stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Reply(json!({
                "messages": [{ "severity": "error", "data": "boot に失敗させた" }]
            })),
            _ => Hooked::Pass,
        });
        repl.feed(&[":restart"]);
        assert!(repl.repl.eng().env().is_none());
        assert_eq!(repl.repl.eng().unplayed(), ["def held := 1"]);
    }

    /// ja: :reset すると、元になる環境が無いと表示して保留を残す
    #[story("F1", "F2")]
    #[test]
    fn reset_すると_元になる環境が無いと表示して保留を残す() {
        let mut repl = Driver::new();
        no_env(&mut repl);

        let out = repl.feed(&[":reset"]);
        // base は終了したプロセスの id。設定し直すと submit の「env が無い」ガードが
        // 無効になり、repl はどの入力にも "Unknown environment." を返すだけになる
        // (何を書いてもエラーになる)。
        assert!(out.contains("元になる環境が無い"), "{out}");
        assert_eq!(repl.repl.eng().unplayed(), ["def held := 1"]);

        repl.unhook();
        assert!(repl.feed(&[":restart"]).contains("1 件"));
        assert!(repl.feed(&["#eval held"]).contains('1'));
    }

    /// ja: 宣言を再実行しようとすると、再実行できなかったと表示して保留にする
    #[story("F1")]
    #[test]
    fn 宣言を再実行しようとすると_再実行できなかったと表示して保留にする() {
        let mut repl = Driver::new();
        no_env(&mut repl);

        let out = repl.feed_with("replay_into", |r| {
            r.replay_into(&["def two := 2".to_string()])
        });

        // 実行すると repl は env 無しのリクエストから Init だけの環境を新しく
        // 作ってしまう。
        // 「再実行した」と報告しながら、設定の import が無い環境に宣言を追加する
        // ことになる。
        assert!(out.contains("再実行できなかった"), "{out}");
        assert_eq!(
            repl.repl.eng().unplayed(),
            ["def two := 2", "def held := 1"]
        );
        assert!(repl.repl.eng().log().is_empty());
    }

    /// ja: sorry を持ち越したまま環境を失うと、その sorry を捨て、:prove には sorry が無いと表示して証明モードを始めない
    #[story("F1", "E1")]
    #[test]
    fn sorry_を持ち越したまま環境を失うと_その_sorry_を捨て_prove_には_sorry_が無いと表示して証明モードを始めない()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem ghostSorry : True := by sorry"]);
        assert!(repl.repl.held().is_some());

        // 完結判定でエンジンが終了し、再起動の boot も失敗する。
        let mut dead = false;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Kill,
            Stage::Before(obj) if !dead && obj.get("cmd").is_some() => {
                dead = true;
                Hooked::Kill
            }
            _ => Hooked::Pass,
        });
        repl.feed(&["def afterGhost := 1"]);

        // 残すと :goals が環境に無い宣言のゴールを表示し、:prove がその無効な
        // proofState で証明モードを始める。
        assert!(repl.repl.held().is_none());
        let out = repl.feed(&[":prove"]);
        assert!(out.contains("sorry が無い"), "{out}");
        assert!(repl.repl.proof().is_none());
    }

    /// ja: 今の環境に送るコマンドには NoEnvironment を返し、新しい環境を作るコマンドはそのまま送る
    #[story("F1")]
    #[test]
    fn 今の環境に送るコマンドには_noenvironment_を返し_新しい環境を作るコマンドはそのまま送る() {
        let mut repl = Driver::new();
        no_env(&mut repl);
        repl.unhook();

        // 環境が無いときにどうするかを決めていない呼び出しは、ここでエラーになる。
        // env キーを付けずに送ると repl は Init だけの環境を作って答えるので、
        // 成功したように見える宣言が次のリクエストで消える。
        let r = repl.repl.eng_mut().send_cmd("def sneaked := 1", false);
        assert!(matches!(r, Err(EngineFault::NoEnvironment(_))), "{r:?}");
        assert!(repl.repl.eng().log().is_empty());

        // 新しい環境を作るための呼び出し (boot と :l) はそのまま送る。
        let resp = repl
            .repl
            .eng_mut()
            .send_cmd("#check Nat", true)
            .expect("fresh");
        assert!(resp.get("env").is_some(), "{resp}");
    }

    /// ja: :t、:i、:p を実行すると、それぞれエンジンが使えないと表示する
    #[story("F1", "D2", "D3")]
    #[test]
    fn t_i_p_を実行すると_それぞれエンジンが使えないと表示する() {
        let mut repl = Driver::new();
        no_env(&mut repl);

        // 送ると Init だけの環境からの答えになる。設定の import が無いので正しく
        // ない答えになるうえ、「エンジンは正常」に見えてしまう。答えが無いことを
        // 「型を取得できなかった」「不明」と表示すると、ユーザーは入力を疑う。
        let out = repl.feed(&[":t 1 + 1", ":i Nat", ":p Nat"]);
        assert_eq!(
            out.matches("エンジンが使えない。:restart で再起動できる")
                .count(),
            3,
            "{out}"
        );
        assert!(repl.repl.eng().env().is_none());
    }
}

mod 解決できない_import_のファイル {
    //! ja: 解決できない import のファイル
    use super::*;

    /// ja: :l すると、読み込めなかったと表示して今の環境を残す
    #[story("B4", "G4")]
    #[test]
    fn l_すると_読み込めなかったと表示して今の環境を残す() {
        let mut repl = Driver::new();
        // 本文は空にしておく。宣言があると、ヘッダを捨てられた環境でその宣言が
        // エラーになり、probe の確認より前に失敗してしまう。
        let path = file(
            &repl,
            "badimport.lean",
            "import NoSuchModuleXYZ\n\n-- 中身は無い\n",
        );
        let out = repl.feed(&[&format!(":l {path}")]);

        // import が 1 つでも解決できないと repl はヘッダを丸ごと捨てて (エラーも
        // 出さずに) 環境を返す。boot と同じ確認をしないと、「読み込んだ」と
        // 報告したうえで、完結判定も補完も宣言も失敗する環境のままになる。
        assert!(out.contains("読み込めなかった"), "{out}");
        assert!(out.contains("import をすべて無視した"), "{out}");
        assert!(
            repl.feed(&["#eval 1 + 1"]).contains('2'),
            "今の環境まで失った"
        );
    }
}

mod 引数の受け取り {
    //! ja: 引数の受け取り
    use super::*;

    /// ja: 数として読めない引数で :undo を実行すると、数が必要だと表示して宣言を取り消さない
    #[story("F2")]
    #[test]
    fn 数として読めない引数で_undo_を実行すると_数が必要だと表示して宣言を取り消さない() {
        // 上付きの ²。Unicode では数字の文字だが、数としては読めない。
        let mut repl = Driver::new();
        repl.feed(&["def a := 1"]);
        repl.feed(&["def b := 2"]);
        let out = repl.feed(&[":undo ²"]);
        assert!(out.contains(":undo には数が必要"), "{out}");
        assert_eq!(repl.declarations().len(), 2, "{out}");
    }

    /// ja: :time に on と off のほかの引数を付けて実行すると、使える引数を表示して設定を変えない
    #[story("A3", "H1")]
    #[test]
    fn time_に_on_と_off_のほかの引数を付けて実行すると_使える引数を表示して設定を変えない() {
        let mut repl = Driver::new();
        let out = repl.feed(&[":time yes"]);
        assert!(out.contains(":time には on か off"), "{out}");
        assert!(!repl.repl.show_time());
    }
}

mod 送る前の確認 {
    //! ja: 送る前の確認
    use super::*;

    /// ja: エンジンに環境が無いときに宣言を入力すると、エンジンが使えないと表示して宣言を記録しない
    #[story("F1")]
    #[test]
    fn エンジンに環境が無いときに宣言を入力すると_エンジンが使えないと表示して宣言を記録しない() {
        // boot に失敗したエンジン。import 無しの環境に宣言を追加すると、
        // 以後何を書いてもエラーになる。
        let mut repl = Driver::new();
        repl.repl.eng_mut().drop_env();
        let out = repl.feed(&["def x := 1"]);
        assert!(out.contains("使えない"), "{out}");
        assert!(repl.declarations().is_empty());
    }
}

mod 証明モード {
    //! ja: 証明モード
    use super::*;

    /// ja: 入力途中のブロックがあるときに :q を実行すると、ブロックを送らずに証明モードを終了し、leani を終了しない
    #[story("E1")]
    #[test]
    fn 入力途中のブロックがあるときに_q_を実行すると_ブロックを送らずに証明モードを終了し_leani_を終了しない()
     {
        // ブロックを送ると、証明が終わって証明モードを抜けたあとの :q になり、
        // leani が終了する。証明モードの :q は証明をやめるコマンドなので、
        // ブロックも捨てる。
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem quitMid : 1 = 1 := by sorry",
            ":prove",
            "exact",
            "  rfl",
        ]);
        let mut quit = true;
        let out = repl.feed_with(":q", |r| quit = r.feed(":q"));
        assert!(!quit, "leani を終了した: {out}");
        assert!(out.contains("証明モードを終了した"), "{out}");
        assert!(repl.repl.proof().is_none());
        assert_eq!(repl.declarations(), ["theorem quitMid : 1 = 1 := by sorry"]);
    }

    /// ja: exact? を入力して証明が終わると、exact? の代わりに提案の exact を宣言に書く
    #[story("E2")]
    #[test]
    fn exact_を入力して証明が終わると_exact_の代わりに提案の_exact_を宣言に書く() {
        // `exact?` のままだと :save したファイルで毎回検索が実行され、
        // 結果も環境によって変わる。
        let mut repl = Driver::new();
        repl.feed(&["theorem t1 (n : Nat) : n + 0 = n := by sorry", ":prove"]);
        // 1 つのタクティクで証明が終わるので、そのまま証明モードを終了する。
        let out = repl.feed(&["exact?"]);
        assert!(out.contains("スクリプトには"), "{out}");
        let done = out.find("証明完了").expect(&out);
        assert!(!out[done..].contains("exact?"), "置き換えた宣言に残った");
        let decl = repl.declarations().pop().expect("宣言が無い");
        assert!(decl.contains("exact ") && !decl.contains("sorry"), "{decl}");
    }

    /// ja: 複数行の文字列で sorry を証明すると、置き換えた宣言の値は入力した文字列と同じになる
    #[story("E3")]
    #[test]
    fn 複数行の文字列で_sorry_を証明すると_置き換えた宣言の値は入力した文字列と同じになる() {
        let mut repl = Driver::new();
        repl.feed(&["def greeting : String := by sorry", ":prove"]);
        let out = repl.feed(&["exact \"Hello", "World\""]);
        assert!(out.contains("証明完了"), "{out}");
        let out = repl.feed(&["greeting.length"]);
        assert!(out.lines().any(|l| l.trim() == "11"), "{out}");
    }

    /// ja: 閉じていないタクティクを入力すると、次の行に続けて 1 つのタクティクとして実行する
    #[story("E1")]
    #[test]
    fn 閉じていないタクティクを入力すると_次の行に続けて_1_つのタクティクとして実行する() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem pair (p q : Prop) (hp : p) (hq : q) : p ∧ q := by sorry",
            ":prove",
        ]);
        let out = repl.feed(&["exact ⟨hp,", "hq⟩"]);
        assert!(out.contains("証明完了"), "{out}");
    }

    /// ja: セミコロンで並べたタクティクを 1 行で入力すると、すべて実行して証明を終える
    #[story("E1")]
    #[test]
    fn セミコロンで並べたタクティクを_1_行で入力すると_すべて実行して証明を終える() {
        let mut repl = Driver::new();
        repl.feed(&["theorem semi : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        let out = repl.feed(&["constructor; rfl; rfl"]);
        assert!(out.contains("証明完了"), "{out}");
    }

    /// ja: パースエラーになるタクティクを入力すると、入力した行の中の位置を表示する
    #[story("E1")]
    #[test]
    fn パースエラーになるタクティクを入力すると_入力した行の中の位置を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem semi2 : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        let out = repl.feed(&["constructor; rfl;; rfl"]);
        assert!(out.contains("<input>:1:17"), "{out}");
    }

    /// ja: 余分な語や括弧のあるタクティクを入力すると、入力したとおりの位置でパースエラーを表示する
    #[story("E1")]
    #[test]
    fn 余分な語や括弧のあるタクティクを入力すると_入力したとおりの位置でパースエラーを表示する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem paren : 1 = 1 := by sorry", ":prove"]);
        let out = repl.feed(&["rfl rfl"]);
        assert!(out.contains("<input>:1:4: expected end of input"), "{out}");
        let out = repl.feed(&["constructor )"]);
        assert!(out.contains("<input>:1:12"), "{out}");
    }

    /// ja: 証明の途中で :goals と :script を実行すると、残りのゴールとそれまでのタクティクを表示する
    #[story("E1")]
    #[test]
    fn 証明の途中で_goals_と_script_を実行すると_残りのゴールとそれまでのタクティクを表示する() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem t2 : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
            "constructor",
        ]);
        assert!(repl.feed(&[":goals"]).contains("1 = 1"));
        assert!(repl.feed(&[":script"]).contains("constructor"));
        repl.feed(&["rfl"]);
        assert!(repl.feed(&["rfl"]).contains("証明完了"));
    }

    /// ja: sorry の無いまま証明モードの外で :done、:goals、:script を実行すると、証明モードではないと表示する
    #[story("E1")]
    #[test]
    fn sorry_の無いまま証明モードの外で_done_goals_script_を実行すると_証明モードではないと表示する()
     {
        // 証明が完成すると leani は自動で証明モードを終了するので、その直後に
        // ユーザーが入力することがある。
        let mut repl = Driver::new();
        assert!(repl.feed(&[":done"]).contains("証明モードではない"));
        assert!(repl.feed(&[":goals"]).contains("証明モードではない"));
        assert!(repl.feed(&[":script"]).contains("証明モードではない"));
    }

    /// ja: sorry のある宣言を :undo してから :prove を実行すると、その前の宣言を残す
    #[story("E1", "F2")]
    #[test]
    fn sorry_のある宣言を_undo_してから_prove_を実行すると_その前の宣言を残す() {
        let mut repl = Driver::new();
        repl.feed(&[
            "def keepme := 42",
            "theorem t0 : 1 = 1 := by sorry",
            ":undo",
            ":prove",
        ]);
        assert!(
            repl.feed(&["keepme"]).contains("42"),
            "手前の宣言が巻き戻された"
        );
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: タクティクのあとで :undo を実行すると、そのタクティクの前のゴールに戻してスクリプトから除く
    #[story("E1")]
    #[test]
    fn タクティクのあとで_undo_を実行すると_そのタクティクの前のゴールに戻してスクリプトから除く() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem t3 : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
            "constructor",
            ":undo",
        ]);
        assert!(
            repl.feed(&[":goals"]).contains('∧'),
            "constructor の前のゴールに戻っていない"
        );
        assert!(!repl.feed(&[":script"]).contains("constructor"));
        assert!(repl.feed(&[":undo"]).contains("取り消せるタクティクが無い"));
    }

    /// ja: 証明モードで :undo n を実行すると、最後の n 個のタクティクを取り消す
    #[story("E1")]
    #[test]
    fn 証明モードで_undo_n_を実行すると_最後の_n_個のタクティクを取り消す() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem tu : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
            "constructor",
            "rfl",
            ":undo 2",
        ]);
        assert!(
            repl.feed(&[":goals"]).contains('∧'),
            "constructor の前に戻っていない"
        );
        assert!(repl.feed(&[":script"]).contains("(空)"));
    }

    /// ja: 証明モードで :prove を実行すると、途中の証明を捨てたと表示して、新しい証明を始める
    #[story("E1")]
    #[test]
    fn 証明モードで_prove_を実行すると_途中の証明を捨てたと表示して_新しい証明を始める() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem tp : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
            "constructor",
        ]);
        let out = repl.feed(&[":prove"]);
        assert!(out.contains("途中の証明を捨てた"), "{out}");
        assert!(out.contains('∧'), "{out}");
    }

    /// ja: タクティクの直後にインデントした行を入力すると、前のタクティクと合わせて 1 つのタクティクとして実行し直す
    #[story("E1", "C2")]
    #[test]
    fn タクティクの直後にインデントした行を入力すると_前のタクティクと合わせて_1_つのタクティクとして実行し直す()
     {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem t7 : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
            "constructor",
        ]);
        // constructor の前のゴールに戻ってから、2 行を 1 つのタクティクとして送る。
        let out = repl.block(&["  <;> rfl"]);
        assert!(out.contains("証明完了"), "{out}");
        assert!(!repl.feed(&["#print axioms t7"]).contains("sorryAx"));
    }

    /// ja: :q か :quit を入力すると、証明モードを終了し、そのあとに入力した式の値を表示する
    #[story("E1")]
    #[test]
    fn q_か_quit_を入力すると_証明モードを終了し_そのあとに入力した式の値を表示する() {
        for quit in [":q", ":quit"] {
            let mut repl = Driver::new();
            repl.feed(&["theorem t6 : 1 = 1 := by sorry", ":prove"]);
            assert!(repl.feed(&[quit]).contains("証明モードを終了した"));
            assert!(repl.repl.proof().is_none());
            let out = repl.feed(&["1 + 1"]);
            assert!(
                out.lines().any(|l| l.trim() == "2"),
                "REPL まで終了した: {out}"
            );
        }
    }

    /// ja: エラーになるタクティクを入力すると、エラーを表示し、スクリプトに記録せずゴールを変えない
    #[story("E1")]
    #[test]
    fn エラーになるタクティクを入力すると_エラーを表示し_スクリプトに記録せずゴールを変えない() {
        let mut repl = Driver::new();
        repl.feed(&["theorem bad : 1 = 1 := by sorry", ":prove"]);
        assert!(repl.feed(&["exact nosuchLemma"]).contains("nosuchLemma"));
        assert!(repl.feed(&[":script"]).contains("(空)"));
        assert!(repl.feed(&[":goals"]).contains("1 = 1"));
    }

    /// ja: エンジンがタクティクにエラーの応答を返すと、そのエラーを表示してゴールを変えない
    #[story("E1")]
    #[test]
    fn エンジンがタクティクにエラーの応答を返すと_そのエラーを表示してゴールを変えない() {
        let mut repl = Driver::new();
        repl.feed(&["theorem lost : 1 = 1 := by sorry", ":prove"]);
        let state = repl.repl.proof().expect("proof").state;
        repl.hook(|stage| match stage {
            Stage::Before(obj) if is_tactic(obj) => {
                Hooked::Reply(json!({ "message": "Unknown proof state." }))
            }
            _ => Hooked::Pass,
        });
        assert!(repl.feed(&["rfl"]).contains("Unknown proof state."));
        assert_eq!(repl.repl.proof().expect("proof").state, state);
        repl.unhook();
        assert!(repl.feed(&[":goals"]).contains("1 = 1"));
    }

    /// ja: エンジンがタクティクの応答で PANIC すると、警告して proofState とスクリプトを変えない
    #[story("E1", "F1")]
    #[test]
    fn エンジンがタクティクの応答で_panic_すると_警告して_proofstate_とスクリプトを変えない() {
        let mut repl = Driver::new();
        repl.feed(&["theorem panicT : 1 = 1 := by sorry", ":prove"]);
        let state = repl.repl.proof().expect("proof").state;
        repl.hook(|stage| match stage {
            Stage::Read(obj, resp) if is_tactic(obj) => Hooked::Reply(with_panic(resp)),
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["rfl"]);
        assert!(out.contains("PANIC した"), "{out}");
        assert!(!out.contains("証明完了"), "{out}");
        let proof = repl.repl.proof().expect("proof");
        assert_eq!(proof.state, state);
        assert!(proof.script.is_empty());
    }

    /// ja: タクティクの応答でエンジンが PANIC したあとに続きの行を入力すると、PANIC したタクティクに続きの行をつなげて送り、その前のタクティクを取り消さない
    #[story("E1", "F1")]
    #[test]
    fn タクティクの応答でエンジンが_panic_したあとに続きの行を入力すると_panic_したタクティクに続きの行をつなげて送り_その前のタクティクを取り消さない()
     {
        // PANIC したタクティクを直前の入力として覚えないと、続きの行をその前の
        // タクティクにつなげ、その前のタクティクを取り消してから送り直す。
        let mut repl = Driver::new();
        repl.feed(&["theorem panicNext : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        repl.feed(&["constructor"]);
        repl.hook(|stage| match stage {
            Stage::Read(obj, resp) if is_tactic(obj) => Hooked::Reply(with_panic(resp)),
            _ => Hooked::Pass,
        });
        assert!(repl.feed(&["skip"]).contains("PANIC した"));
        repl.unhook();
        let out = repl.block(&["  <;> rfl"]);
        assert!(out.contains("⊢ 2 = 2") && !out.contains('∧'), "{out}");
        let proof = repl.repl.proof().expect("proof");
        assert_eq!(proof.script, ["constructor", "skip\n  <;> rfl"]);
    }

    /// ja: エンジンが読み取れない提案を返すと、読み取れなかったと表示して入力したタクティクを記録する
    #[story("E2")]
    #[test]
    fn エンジンが読み取れない提案を返すと_読み取れなかったと表示して入力したタクティクを記録する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem cut : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        repl.hook(|stage| match stage {
            Stage::Read(obj, resp) if is_tactic(obj) => {
                Hooked::Reply(with_info(resp, "Try this: exact (foo"))
            }
            _ => Hooked::Pass,
        });
        assert!(
            repl.feed(&["constructor"])
                .contains("提案を読み取れなかった")
        );
        assert!(repl.feed(&[":script"]).contains("constructor"));
    }

    /// ja: 応答に sorry の位置が無いまま証明を終えると、位置を読み取れなかったと表示して宣言を sorry のまま残す
    #[story("E3")]
    #[test]
    fn 応答に_sorry_の位置が無いまま証明を終えると_位置を読み取れなかったと表示して宣言を_sorry_のまま残す()
     {
        // 宣言の応答から sorry の位置を消して、位置が分からない状態を作る。
        let mut repl = Driver::new();
        repl.hook(|stage| match stage {
            Stage::Read(obj, resp) if cmd(obj).starts_with("theorem lostPos") => {
                Hooked::Reply(without_pos(resp))
            }
            _ => Hooked::Pass,
        });
        repl.feed(&["theorem lostPos : 1 = 1 := by sorry", ":prove"]);
        assert!(
            repl.feed(&["rfl"])
                .contains("sorry の位置を読み取れなかった")
        );
        assert_eq!(repl.declarations(), ["theorem lostPos : 1 = 1 := by sorry"]);
    }

    /// 応答の sorries から位置を消す。
    fn without_pos(resp: &Json) -> Json {
        let mut r = resp.clone();
        if let Some(ss) = r.get_mut("sorries").and_then(Json::as_array_mut) {
            for sy in ss {
                if let Some(o) = sy.as_object_mut() {
                    o.remove("pos");
                    o.remove("endPos");
                }
            }
        }
        r
    }

    /// ja: sorry の残る宣言があるときに証明モードの外で :goals を実行すると、その sorry のゴールを表示する
    #[story("E1")]
    #[test]
    fn sorry_の残る宣言があるときに証明モードの外で_goals_を実行すると_その_sorry_のゴールを表示する()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem t4 : 3 = 3 := by sorry"]);
        let out = repl.feed(&[":goals"]);
        assert!(out.contains("sorry 1"), "{out}");
        assert!(out.contains("3 = 3"), "{out}");
    }
}

mod 項の位置の_sorry {
    //! ja: 項の位置の sorry
    //!
    //! `:= sorry` の位置にはタクティクを書けないので、置き換えに失敗する。
    use super::*;

    /// ja: タクティクで証明を終えると、sorry のままだと表示して元の宣言を残す
    #[story("E3")]
    #[test]
    fn タクティクで証明を終えると_sorry_のままだと表示して元の宣言を残す() {
        let mut repl = Driver::new();
        repl.feed(&["def termSorry : Nat := sorry", ":prove"]);
        let out = repl.feed(&["exact 0"]);
        assert!(out.contains("sorry のまま"), "{out}");
        // sorry のままの宣言が残っているので、名前としては引き続き参照できる。
        // 値では確かめない。sorry に依存する項は、Lean が評価を拒むため。
        assert_eq!(repl.declarations(), ["def termSorry : Nat := sorry"]);
        assert!(repl.feed(&["#print termSorry"]).contains("termSorry"));
    }
}

mod 環境全体が置き換わるとき {
    //! ja: 環境全体が置き換わるとき
    use super::*;

    /// ja: 証明モードで :l を実行すると、証明モードを終了する
    #[story("B4", "E1")]
    #[test]
    fn 証明モードで_l_を実行すると_証明モードを終了する() {
        // 前の環境の proofState を持ったままだと、送っても新しい環境と合わない。
        let mut repl = Driver::new();
        let path = file(&repl, "other.lean", "def other := 1\n");
        repl.feed(&["theorem t5 : 1 = 1 ∧ 2 = 2 := by sorry", ":prove"]);
        repl.feed(&[&format!(":l {path}")]);
        assert!(
            repl.feed(&[":goals"]).contains("証明モードではない"),
            "proofState が残った"
        );
    }
}

mod 折り返した提案 {
    //! ja: 折り返した提案
    //!
    //! simp? の結果は 100 桁前後で折り返される。2 行目以降を取り出さないと、閉じていない
    //! スクリプトを「証明完了」として表示したまま何も知らせない (項の位置の sorry は
    //! 置き換えても再実行がエラーになるので、問題に気付く場所が無い)。
    use super::*;

    const HYPS: &str = "(hypothesisNumberOne : a = 1) (hypothesisNumberTwo : b = 2) \
        (hypothesisNumberThree : c = 3) (hypothesisNumberFour : d = 4) \
        (hypothesisNumberFive : e = 5) (hypothesisNumberSix : f = 6)";
    const SIMP: &str = "simp? [hypothesisNumberOne, hypothesisNumberTwo, hypothesisNumberThree, \
        hypothesisNumberFour, hypothesisNumberFive, hypothesisNumberSix]";

    /// ja: その提案で証明を終えると、提案の 2 行目以降も含めて sorry を置き換える
    #[story("E2", "E3")]
    #[test]
    fn その提案で証明を終えると_提案の_2_行目以降も含めて_sorry_を置き換える() {
        // 途中で切れたスクリプトでは置き換えが失敗し、成功したはずの証明が捨てられる。
        let mut repl = Driver::new();
        repl.feed(&[&format!(
            "theorem folded (a b c d e f : Nat) {HYPS} : a + b + c + d + e + f = 21 := by sorry"
        )]);
        repl.feed(&[":prove", SIMP]);

        let decls = repl.declarations();
        let decl = decls.last().expect("宣言");
        assert!(!decl.contains("sorry"), "{decl}");
        assert!(decl.contains("hypothesisNumberSix"), "{decl}");
        assert!(balanced(decl), "{decl}");
    }

    /// ja: 項の位置の sorry を折り返した提案で証明すると、スクリプトを最後の行まで表示する
    #[story("E2")]
    #[test]
    fn 項の位置の_sorry_を折り返した提案で証明すると_スクリプトを最後の行まで表示する() {
        // 表示したスクリプトは、置き換えが成功したかどうかに関係なく画面に残る。
        // 途中で切れていると、「証明完了」と表示したまま誰も気付けない。
        let mut repl = Driver::new();
        repl.feed(&[&format!(
            "theorem twoHoles (a b c d e f : Nat) {HYPS} : (a + b + c + d + e + f = 21) ∧ True := ⟨sorry, sorry⟩"
        )]);
        repl.feed(&[":prove 1"]);
        let out = repl.feed(&[SIMP]);

        assert!(out.contains("証明完了"), "{out}");
        assert!(
            out.contains("hypothesisNumberSix"),
            "スクリプトを途中で切った: {out}"
        );
    }
}

mod sorry_が複数あるとき {
    //! ja: sorry が複数あるとき
    //!
    //! repl は sorry ごとに位置を返すので、leani はその位置で 1 個だけを置き換える。
    //! テキストの "sorry" を数えて位置を決めると、2 個以上あるときに置き換えられず、
    //! 宣言が sorry のままなのに「証明完了」と表示することになる。
    use super::*;

    /// ja: :prove 1 で選んだ sorry を証明すると、その sorry だけを置き換える
    #[story("E1", "E3")]
    #[test]
    fn prove_1_で選んだ_sorry_を証明すると_その_sorry_だけを置き換える() {
        let mut repl = Driver::new();
        repl.feed(&[
            "theorem two : 1 = 1 ∧ 2 = 2 := ⟨by sorry, by sorry⟩",
            ":prove 1",
        ]);
        let out = repl.feed(&["rfl"]);

        assert!(out.contains("証明完了"), "{out}");
        let decls = repl.declarations();
        let decl = decls.last().expect("宣言");
        assert!(decl.contains("by rfl"), "{decl}");
        assert_eq!(
            decl.matches("sorry").count(),
            1,
            "もう 1 つの sorry まで置き換えた: {decl}"
        );
    }

    /// ja: 最初の sorry を証明したあとで :prove して残りの sorry を証明すると、sorry の無い宣言になる
    #[story("E1", "E3")]
    #[test]
    fn 最初の_sorry_を証明したあとで_prove_して残りの_sorry_を証明すると_sorry_の無い宣言になる() {
        let mut repl = Driver::new();
        repl.feed(&["theorem both : 1 = 1 ∧ 2 = 2 := ⟨by sorry, by sorry⟩"]);
        repl.feed(&[":prove 1", "rfl", ":prove", "rfl"]);

        let decls = repl.declarations();
        let decl = decls.last().expect("宣言");
        assert!(!decl.contains("sorry"), "{decl}");
    }

    /// ja: 単独の行にある sorry を証明すると、インデントを変えずに sorry をタクティクに置き換える
    #[story("E1", "E3")]
    #[test]
    fn 単独の行にある_sorry_を証明すると_インデントを変えずに_sorry_をタクティクに置き換える() {
        // 前後の空白まで変えると "    sorry" が " trivial" になり、インデントが
        // 浅くなって by ブロックの外に出る (unexpected identifier)。
        let mut repl = Driver::new();
        repl.block(&[
            "example : True := by",
            "  have h : True := by",
            "    sorry",
            "  exact h",
        ]);
        repl.feed(&[":prove"]);
        let out = repl.feed(&["trivial"]);

        assert!(out.contains("証明完了"), "{out}");
        assert!(
            !out.contains('^'),
            "置き換えた宣言がエラーになっている: {out}"
        );
        let decls = repl.declarations();
        assert_eq!(
            decls.last().map(String::as_str),
            Some("example : True := by\n  have h : True := by\n    trivial\n  exact h"),
            "{decls:?}"
        );
    }

    /// ja: インデントのある宣言の sorry を順に証明すると、それぞれの sorry を置き換える
    #[story("E1", "E3")]
    #[test]
    fn インデントのある宣言の_sorry_を順に証明すると_それぞれの_sorry_を置き換える() {
        let mut repl = Driver::new();
        repl.block(&[
            "theorem tidy : True ∧ True := by",
            "  constructor",
            "  · sorry",
            "  · sorry",
        ]);
        for _ in 0..2 {
            repl.feed(&[":prove", "trivial"]);
        }

        assert!(
            repl.feed(&["#print axioms tidy"])
                .contains("does not depend on any axioms")
        );
        let decls = repl.declarations();
        assert_eq!(
            decls.first().map(String::as_str),
            Some("theorem tidy : True ∧ True := by\n  constructor\n  · trivial\n  · trivial"),
            "{decls:?}"
        );
    }

    /// ja: 項の位置の sorry の置き換えに失敗したあとで :prove 2 を実行すると、残りの sorry のゴールを表示する
    #[story("E3")]
    #[test]
    fn 項の位置の_sorry_の置き換えに失敗したあとで_prove_2_を実行すると_残りの_sorry_のゴールを表示する()
     {
        // 項の位置の sorry にはタクティクを書けない。元に戻すときに持ち越した sorry まで
        // 捨てると、残っている sorry の証明を :prove で続けられなくなる。
        let mut repl = Driver::new();
        repl.feed(&["def two : Nat × Nat := (sorry, sorry)", ":prove 1"]);
        let out = repl.feed(&["exact 0"]);

        assert!(out.contains("sorry のまま"), "{out}");
        assert_eq!(
            repl.declarations(),
            ["def two : Nat × Nat := (sorry, sorry)"]
        );
        assert!(
            repl.feed(&[":prove 2"]).contains("Nat"),
            "残りの sorry の証明を始められない"
        );
    }
}

mod タクティクの途中でエンジンが変わったとき {
    //! ja: タクティクの途中でエンジンが変わったとき
    //!
    //! proofState は前のプロセスのもの。新しいエンジンは番号を 0 から付け直す
    //! ので、そのまま送ると別の証明の状態に対する応答が返ってくる。
    use super::*;

    /// ja: タクティクを送るときにエンジンが異常終了すると、証明モードを終了し、sorry のある宣言を残す
    #[story("F1", "E1")]
    #[test]
    fn タクティクを送るときにエンジンが異常終了すると_証明モードを終了し_sorry_のある宣言を残す() {
        let mut repl = Driver::new();
        repl.feed(&[
            "def keep := 7",
            "theorem twoGoals : 1 = 1 ∧ 2 = 2 := by sorry",
            ":prove",
        ]);

        die_once(&mut repl, is_tactic);
        let out = repl.feed(&["constructor"]);

        assert!(
            !out.contains("証明完了"),
            "再起動したエンジンの応答をそのまま使った: {out}"
        );
        assert!(out.contains("証明モードを終了した"), "{out}");
        assert!(repl.repl.proof().is_none());

        // 証明モードを終了したのに last.proof が立っていると、続きのインデントした行で
        // 実際の宣言が pop される (取り消した中身も消えるので元に戻せない)。
        repl.unhook();
        repl.feed(&["  exact rfl"]);
        assert!(
            repl.declarations()
                .contains(&"theorem twoGoals : 1 = 1 ∧ 2 = 2 := by sorry".to_string())
        );
    }

    /// ja: タクティクを Ctrl-C で中断すると再開できると表示し、そのあと :prove して証明すると sorry を置き換える
    #[story("A4", "F1", "E1")]
    #[test]
    fn タクティクを_ctrl_c_で中断すると再開できると表示し_そのあと_prove_して証明すると_sorry_を置き換える()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem again : 1 = 1 := by sorry", ":prove"]);

        interrupt_after_write(&mut repl, is_tactic);
        let out = repl.feed(&["rfl"]);
        assert!(out.contains("再開できる"), "{out}");

        // replay で戻った宣言の sorry を取得し直していないと、宣言はあるのに
        // :prove が「sorry が無い」と表示するだけになる。
        repl.unhook();
        repl.feed(&[":prove", "rfl"]);
        let decls = repl.declarations();
        assert!(!decls.last().expect("宣言").contains("sorry"), "{decls:?}");
    }
}

mod エラーになった宣言の_sorry {
    //! ja: エラーになった宣言の sorry
    //!
    //! 環境に含まれていない宣言の sorry は置き換えられない。持ち越すと、置き換えに
    //! 失敗した直後に「sorry 1 個」と表示してから「sorry 2 個」と表示し直す。
    use super::*;

    /// ja: その宣言を入力すると、ゴールと :prove の案内を表示せず、:prove は sorry が無いと表示する
    #[story("E1", "E3")]
    #[test]
    fn その宣言を入力すると_ゴールと_prove_の案内を表示せず_prove_は_sorry_が無いと表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&["theorem ng : True := ⟨by sorry, nonsense⟩"]);

        assert!(!out.contains("proofState"), "{out}");
        assert!(!out.contains(":prove"), "{out}");
        assert!(repl.repl.held().is_none());
        assert!(repl.feed(&[":prove"]).contains("sorry が無い"));
    }

    /// ja: sorry の置き換えに失敗すると、置き換えに使った宣言の sorry ではなく元の sorry の数を表示する
    #[story("E1", "E3")]
    #[test]
    fn sorry_の置き換えに失敗すると_置き換えに使った宣言の_sorry_ではなく元の_sorry_の数を表示する()
    {
        let mut repl = Driver::new();
        repl.feed(&["def nums : Nat × Nat := (sorry, sorry)", ":prove 1"]);
        let out = repl.feed(&["exact 0"]); // 項の位置なのでタクティクは書けない

        assert!(out.contains("sorry のまま"), "{out}");
        assert!(!out.contains("sorry 1 [proofState"), "{out}");
        assert!(out.contains("sorry 2 個"), "{out}");
        assert_eq!(
            repl.declarations(),
            ["def nums : Nat × Nat := (sorry, sorry)"]
        );
    }
}

mod 依存している公理 {
    //! ja: 依存している公理
    use super::*;

    /// ja: sorry の無い定理に #print axioms を実行すると、公理に依存しないと表示する
    #[story("E4")]
    #[test]
    fn sorry_の無い定理に_print_axioms_を実行すると_公理に依存しないと表示する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem ax1 : 1 = 1 := rfl"]);
        assert!(
            repl.feed(&["#print axioms ax1"])
                .contains("does not depend on any axioms")
        );
    }

    /// ja: sorry のある宣言に #print axioms を実行すると、sorryAx を表示する
    #[story("E4")]
    #[test]
    fn sorry_のある宣言に_print_axioms_を実行すると_sorryax_を表示する() {
        let mut repl = Driver::new();
        repl.feed(&["def ax2 : Nat := sorry"]);
        assert!(repl.feed(&["#print axioms ax2"]).contains("sorryAx"));
    }

    /// ja: sorry を証明で置き換えた定理に #print axioms を実行すると、公理に依存しないと表示する
    #[story("E4", "E1", "E3")]
    #[test]
    fn sorry_を証明で置き換えた定理に_print_axioms_を実行すると_公理に依存しないと表示する() {
        // 置き換えられたかを公理の側から確認できる。あいだに環境を進める入力を
        // 挟むと持ち越した proofState を捨てるので、続けて入力する。
        let mut repl = Driver::new();
        repl.feed(&["theorem ax3 : 1 = 1 := by sorry", ":prove", "rfl"]);
        assert!(
            repl.feed(&["#print axioms ax3"])
                .contains("does not depend on any axioms")
        );
    }
}

mod 入力の判定の途中でエンジンが異常終了したとき {
    //! ja: 入力の判定の途中でエンジンが異常終了したとき
    //!
    //! 完結判定もエンジンとの通信なので、そこでエンジンが異常終了することがある。guard が
    //! エンジンを再起動すると証明モードは終了するが、その行の処理はまだ続いている。
    use super::*;

    /// ja: 証明モードでタクティクを入力すると、その行を実行しなかったと表示し、:prove で再開できると表示する
    #[story("F1", "E1")]
    #[test]
    fn 証明モードでタクティクを入力すると_その行を実行しなかったと表示し_prove_で再開できると表示する()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem probeDied : 1 = 1 := by sorry", ":prove"]);

        die_once(&mut repl, |o| o.get("cmd").is_some());
        let out = repl.feed(&["rfl"]);
        repl.unhook();

        // 証明モードが終了したあとに command として処理すると、タクティクが
        // 宣言として送られて "expected command" になる。
        assert!(!out.contains("expected command"), "{out}");
        assert!(out.contains("実行しなかった"), "{out}");
        // そのうえ submit_cmd の clear_pending が取得し直した sorry を消すので、
        // 直前に表示した「:prove で再開できる」が正しくなくなる。
        assert!(out.contains("再開できる"), "{out}");
        let decls = repl.declarations();
        assert!(decls.last().expect("宣言").contains("sorry"), "{decls:?}");
        assert!(
            repl.feed(&[":prove"]).contains('⊢'),
            "案内どおりに再開できない"
        );
    }
}

mod 完結の判定を中断したとき {
    //! ja: 完結の判定を中断したとき
    //!
    //! Ctrl-C で判定を止めたら、ユーザーは入力を送りたくない。判定の結果が無いまま
    //! 送ると、式も宣言として送ることになる。
    use super::*;

    /// 完結の判定のリクエストで、src を含むものか。
    fn probes(obj: &Json, src: &str) -> bool {
        cmd(obj).contains("runParserCategory") && cmd(obj).contains(src)
    }

    /// ja: 宣言の判定を Ctrl-C で止めると、実行しなかったと表示して宣言を記録しない
    #[story("A4", "C1")]
    #[test]
    fn 宣言の判定を_ctrl_c_で止めると_実行しなかったと表示して宣言を記録しない() {
        let mut repl = Driver::new();
        let hit = interrupt_after_write(&mut repl, |o| probes(o, "stopped"));
        let out = repl.feed(&["def stopped := 1"]);
        assert!(hit.load(SeqCst), "判定を止めていない");
        repl.unhook();

        assert!(out.contains("実行しなかった"), "{out}");
        assert!(repl.declarations().is_empty(), "{:?}", repl.declarations());
    }

    /// ja: 前の宣言の続きを空行で確定するときの判定を Ctrl-C で止めると、取り消した宣言を戻す
    #[story("A4", "C6")]
    #[test]
    fn 前の宣言の続きを空行で確定するときの判定を_ctrl_c_で止めると_取り消した宣言を戻す() {
        let mut repl = Driver::new();
        repl.feed(&["def a := 1"]);

        // 同じ src の判定は、続きの行を受け取ったときにも送る。空行で確定するときの
        // 2 回目を止める。
        let hit = Arc::new(AtomicBool::new(false));
        let seen = hit.clone();
        let mut n = 0;
        repl.hook(move |stage| match stage {
            Stage::Written(obj) if probes(obj, "+ (") => {
                n += 1;
                if n == 2 {
                    seen.store(true, SeqCst);
                    Hooked::Interrupt
                } else {
                    Hooked::Pass
                }
            }
            _ => Hooked::Pass,
        });
        repl.feed(&["  + ("]); // 前の宣言の続き。宣言は取り消され、続きを待つ
        repl.feed(&[""]);
        assert!(hit.load(SeqCst), "確定の判定を止めていない");
        repl.unhook();

        assert!(
            repl.feed(&["a"]).contains('1'),
            "取り消した宣言が戻っていない"
        );
        assert_eq!(repl.declarations().len(), 1);
    }

    /// ja: 判定でエンジンが異常終了したあとの再実行を Ctrl-C で止めると、取り消した宣言を保留の後ろに並べる
    #[story("A4", "F1")]
    #[test]
    fn 判定でエンジンが異常終了したあとの再実行を_ctrl_c_で止めると_取り消した宣言を保留の後ろに並べる()
     {
        // 取り消した宣言 r3 は、保留にした r2 より後ろにあった。r3 をすぐに再実行
        // すると、ユーザーが止めた再実行を続けることになり、:restart では r3 が r2
        // より先に実行される。
        let mut repl = Driver::new();
        for one in ["def r1 := 1", "def r2 := 2", "def r3 := 3"] {
            repl.feed(&[one]);
        }

        let (mut died, mut hit) = (false, false);
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if !died && probes(obj, "+ (") => {
                died = true;
                Hooked::Kill
            }
            Stage::Written(obj) if died && !hit && cmd(obj).starts_with("def r2") => {
                hit = true;
                Hooked::Interrupt
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["  + ("]); // r3 の続き。r3 を取り消して判定する
        repl.unhook();

        assert!(out.contains("再実行を中断した"), "{out}");
        assert_eq!(
            out.matches("入力した行は実行しなかった").count(),
            1,
            "{out}"
        );
        assert_eq!(repl.declarations(), ["def r1 := 1"]);
        assert_eq!(repl.repl.eng().unplayed(), ["def r2 := 2", "def r3 := 3"]);
    }
}

mod 保留と環境の切り替え {
    //! ja: 保留と環境の切り替え
    //!
    //! replay でエラーになった宣言は保留 (`Engine::unplayed`) に残る。環境を作り
    //! 直す操作で何も表示せずに消すと、「保留にした」と表示した直後に
    //! 消えることになる。
    use super::*;

    /// 保留を 1 件作る。読み込んだファイルから依存先を消す。
    fn strand(repl: &mut Driver, name: &str) -> String {
        let lib = file(
            repl,
            &format!("{name}.lean"),
            &format!("def {name}Dep := 1\n"),
        );
        repl.feed(&[&format!(":l {lib}")]);
        repl.feed(&[&format!("def {name}Use := {name}Dep + 1")]);
        std::fs::write(&lib, "def other := 9\n").expect("write");
        repl.feed(&[":restart"]);
        assert_eq!(
            repl.repl.eng().unplayed(),
            [format!("def {name}Use := {name}Dep + 1")]
        );
        lib
    }

    /// ja: 保留があるときに :env で切り替えると、保留を引き継ぐ
    #[story("G5", "F1")]
    #[test]
    fn 保留があるときに_env_で切り替えると_保留を引き継ぐ() {
        let mut repl = Driver::new();
        strand(&mut repl, "envKeep");

        repl.feed(&[":env wide"]);
        assert_eq!(
            repl.repl.eng().unplayed(),
            ["def envKeepUse := envKeepDep + 1"]
        );
    }

    /// ja: 保留があるときに :l すると、保留を捨てたと表示する
    #[story("B4", "F1")]
    #[test]
    fn 保留があるときに_l_すると_保留を捨てたと表示する() {
        let mut repl = Driver::new();
        strand(&mut repl, "loadDrop");

        let other = file(&repl, "other2.lean", "def zz := 1\n");
        let out = repl.feed(&[&format!(":l {other}")]);

        assert!(out.contains("捨てた"), "{out}");
        assert!(repl.repl.eng().unplayed().is_empty());
    }
}

mod sorry_の置き換えの途中でエンジンが異常終了したとき {
    //! ja: sorry の置き換えの途中でエンジンが異常終了したとき
    use super::*;

    /// ja: 証明を終えると、再起動したエンジンで sorry を置き換え、sorry のままとは表示しない
    #[story("E3", "F1")]
    #[test]
    fn 証明を終えると_再起動したエンジンで_sorry_を置き換え_sorry_のままとは表示しない() {
        let mut repl = Driver::new();
        repl.feed(&["theorem died : True := by sorry", ":prove"]);

        die_once(&mut repl, |o| cmd(o).contains("by trivial"));
        let out = repl.feed(&["trivial"]);
        repl.unhook();

        // guard がエンジンを再起動して再送し、置き換えた宣言は成功している。世代だけを
        // 見て「sorry のまま」と報告すると、sorry のままのテキストを再実行して
        // 重複エラーになった宣言が保留にずっと残る (:restart のたびに
        // 「再実行に失敗した宣言」と表示される)。
        assert_eq!(repl.declarations(), ["theorem died : True := by trivial"]);
        assert!(!out.contains("sorry のままにしておく"), "{out}");
        assert!(
            repl.repl.eng().unplayed().is_empty(),
            "{:?}",
            repl.repl.eng().unplayed()
        );
    }

    /// ja: 再起動したエンジンで置き換えた宣言がエラーになると、再起動したので sorry のままにすると表示する
    #[story("E3", "F1")]
    #[test]
    fn 再起動したエンジンで置き換えた宣言がエラーになると_再起動したので_sorry_のままにすると表示する()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem died2 : True := by sorry", ":prove"]);

        let mut hit = 0;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if cmd(obj).contains("by trivial") => {
                hit += 1;
                if hit == 1 {
                    Hooked::Kill
                } else {
                    let error = json!({
                        "severity": "error", "data": "boom", "pos": { "line": 1, "column": 0 }
                    });
                    Hooked::Reply(json!({ "env": 0, "messages": [error] }))
                }
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["trivial"]);
        repl.unhook();

        assert!(
            out.contains("エンジンを再起動したので、sorry のままにしておく"),
            "{out}"
        );
        assert_eq!(repl.declarations(), ["theorem died2 : True := by sorry"]);
    }
}

mod sorry_の置き換えを中断したとき {
    //! ja: sorry の置き換えを中断したとき
    use super::*;

    /// ja: 置き換えと再起動後の再実行を Ctrl-C で止めると、元の宣言を保留の後ろに並べる
    #[story("E3", "F1")]
    #[test]
    fn 置き換えと再起動後の再実行を_ctrl_c_で止めると_元の宣言を保留の後ろに並べる() {
        let mut repl = Driver::new();
        repl.feed(&[
            "def baseVal := 1",
            "theorem useIt : 1 = 1 := by sorry",
            ":prove",
        ]);

        // 置き換えた宣言の実行と、再起動のあとの def baseVal の再実行を Ctrl-C で止める。
        let mut hits = 0;
        repl.hook(move |stage| match stage {
            Stage::Written(obj)
                if (hits == 0 && cmd(obj).contains("by rfl"))
                    || (hits == 1 && cmd(obj) == "def baseVal := 1") =>
            {
                hits += 1;
                Hooked::Interrupt
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["rfl"]);
        repl.unhook();

        // 先に実行すると、useIt が baseVal より前に並ぶ。
        assert!(repl.declarations().is_empty(), "{out}");
        assert_eq!(
            repl.repl.eng().unplayed(),
            ["def baseVal := 1", "theorem useIt : 1 = 1 := by sorry"],
            "{out}"
        );
        assert_eq!(out.matches("件を再実行した").count(), 1, "{out}");
    }
}

mod 再起動に失敗したときの証明モード {
    //! ja: 再起動に失敗したときの証明モード
    use super::*;

    /// ja: タクティクの判定中にエンジンが異常終了すると、再起動できなかったと表示して証明モードを終了する
    #[story("F1", "E1")]
    #[test]
    fn タクティクの判定中にエンジンが異常終了すると_再起動できなかったと表示して証明モードを終了する()
     {
        let mut repl = Driver::new();
        repl.feed(&["theorem ghost : True := by sorry", ":prove"]);

        // 完結判定でエンジンが終了し、再起動の boot も失敗する。
        let mut dead = false;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Kill,
            Stage::Before(obj) if !dead && obj.get("cmd").is_some() => {
                dead = true;
                Hooked::Kill
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["trivial"]);

        // 証明モードを終了しないと、以降どの行にも赤い "Unknown proof state." だけを返す
        // 使えない証明モードのままになる (終了する方法の案内も表示されない)。
        assert!(out.contains("再起動できなかった"), "{out}");
        assert!(out.contains("証明モードを終了した"), "{out}");
        assert!(repl.repl.proof().is_none());

        repl.unhook();
        assert!(repl.feed(&[":restart"]).contains("1 件"));
    }

    /// ja: タクティクを送るときにエンジンが異常終了すると、証明モードの終了を 1 回だけ表示する
    #[story("E1", "F1")]
    #[test]
    fn タクティクを送るときにエンジンが異常終了すると_証明モードの終了を_1_回だけ表示する() {
        let mut repl = Driver::new();
        repl.feed(&["theorem twice : True := by sorry", ":prove"]);

        // タクティクの送信でエンジンが終了し、再起動の boot も失敗する。
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) || is_tactic(obj) => Hooked::Kill,
            _ => Hooked::Pass,
        });
        let out = repl.feed(&["trivial"]);

        assert_eq!(out.matches("証明モードを終了した").count(), 1, "{out}");
        assert!(repl.repl.proof().is_none());
    }
}

mod 環境の切り替え {
    //! ja: 環境の切り替え
    use super::*;

    /// ja: import を足して起動した core で :env core を実行すると、設定の core に切り替える
    #[story("G5")]
    #[test]
    fn import_を足して起動した_core_で_env_core_を実行すると_設定の_core_に切り替える() {
        // -e core -i Lean.Elab.Frontend で起動したとき。名前だけを比べると
        // 「すでに core」と表示して、設定にある core に戻れない。
        let sb = sandbox();
        let table = load_config(&sb.ctx.config).expect("config");
        let extra = ["Lean.Elab.Frontend".to_string()];
        let cfg = resolve(&sb.ctx, Some("core"), None, &extra, &table).expect("resolve");
        let out = Sink::default();
        let mut repl = Repl::new(
            &sb.ctx,
            cfg,
            None,
            Box::new(out.clone()),
            Box::new(FakeSearch::default()),
        )
        .expect("起動できない");
        let shown = || std::mem::take(&mut *out.0.lock().expect("sink"));
        shown();

        repl.feed(":env core");
        let first = shown();
        assert!(!first.contains("すでに"), "{first}");
        assert!(repl.eng().cfg().imports.is_empty(), "{first}");

        repl.feed(":env core");
        assert!(shown().contains("すでに core"));
        repl.close();
    }

    /// ja: 設定に無い今の環境の名前で :env を実行すると、すでにその環境だと表示する
    #[story("G5")]
    #[test]
    fn 設定に無い今の環境の名前で_env_を実行すると_すでにその環境だと表示する() {
        // -p から推測した環境は設定に無いので、設定から探すと見つからない。
        let sb = sandbox();
        let table = load_config(&sb.ctx.config).expect("config");
        let mut cfg = resolve(&sb.ctx, Some("core"), None, &[], &table).expect("resolve");
        cfg.name = "myproj".to_string();
        let out = Sink::default();
        let mut repl = Repl::new(
            &sb.ctx,
            cfg,
            None,
            Box::new(out.clone()),
            Box::new(FakeSearch::default()),
        )
        .expect("起動できない");
        let shown = || std::mem::take(&mut *out.0.lock().expect("sink"));
        shown();

        repl.feed(":env myproj");
        let got = shown();
        assert!(got.contains("すでに myproj"), "{got}");
        repl.close();
    }

    /// ja: 設定ファイルが TOML として読めないときに今の環境の名前で :env を実行すると、設定ファイルを読めないと表示する
    #[story("G5")]
    #[test]
    fn 設定ファイルが_toml_として読めないときに今の環境の名前で_env_を実行すると_設定ファイルを読めないと表示する()
     {
        let sb = sandbox();
        let table = load_config(&sb.ctx.config).expect("config");
        let mut cfg = resolve(&sb.ctx, Some("core"), None, &[], &table).expect("resolve");
        cfg.name = "myproj".to_string();
        let out = Sink::default();
        let mut repl = Repl::new(
            &sb.ctx,
            cfg,
            None,
            Box::new(out.clone()),
            Box::new(FakeSearch::default()),
        )
        .expect("起動できない");
        let shown = || std::mem::take(&mut *out.0.lock().expect("sink"));
        shown();
        std::fs::write(&sb.ctx.config, "default = \n").expect("write config");

        repl.feed(":env myproj");
        let got = shown();
        assert!(got.contains("設定ファイルを読めない"), "{got}");
        assert!(!got.contains("すでに"), "{got}");
        repl.close();
    }

    /// ja: :time と :l のあとで :env で切り替えると、:time の設定と読み込んだファイルの宣言を残す
    #[story("G1", "G5")]
    #[test]
    fn time_と_l_のあとで_env_で切り替えると_time_の設定と読み込んだファイルの宣言を残す() {
        let mut repl = Driver::new();
        let path = repl.tmp().join("switched.lean").display().to_string();
        repl.feed(&["def switched := 11", &format!(":save {path}"), ":reset"]);
        repl.feed(&[&format!(":l {path}"), ":time", ":env wide"]);

        assert_eq!(repl.repl.eng().cfg().name, "wide");
        assert!(repl.repl.show_time(), ":time の設定が消えた");
        assert!(
            repl.feed(&["switched"]).contains("11"),
            ":l したファイルが引き継がれていない"
        );
    }

    /// ja: 設定に無い名前で :env を実行すると、設定に無いと表示し、環境を変えずに、そのあとに入力した式の値を表示する
    #[story("G5")]
    #[test]
    fn 設定に無い名前で_env_を実行すると_設定に無いと表示し_環境を変えずに_そのあとに入力した式の値を表示する()
     {
        let mut repl = Driver::new();
        let before = repl.repl.eng().cfg().name.clone();
        assert!(repl.feed(&[":env nosuch"]).contains("設定に無い"));
        assert_eq!(repl.repl.eng().cfg().name, before);
        let out = repl.feed(&["1 + 1"]);
        assert!(
            out.lines().any(|l| l.trim() == "2"),
            "環境を失ってセッションが終了している: {out}"
        );
    }

    /// ja: 起動できない環境に :env で切り替えると、起動できなかったと表示して元の環境に戻る
    #[story("G4", "G5")]
    #[test]
    fn 起動できない環境に_env_で切り替えると_起動できなかったと表示して元の環境に戻る() {
        // import が成功するかは boot するまで分からない。今のエンジンは kill 済み
        // なので、そのままエラーを返すとセッションごと消える。
        let mut repl = Driver::new();
        only_core(&mut repl);
        let out = repl.feed(&[":env wide"]);

        assert!(out.contains("起動できなかった"), "{out}");
        assert_eq!(repl.repl.eng().cfg().name, "core", "元の環境に戻っていない");
        assert!(repl.feed(&["1 + 1"]).contains('2'), "使えなくなっている");
    }

    /// ja: 引数なしで :env を実行すると、今の環境と、切り替え先の環境の一覧を表示する
    #[story("G5")]
    #[test]
    fn 引数なしで_env_を実行すると_今の環境と_切り替え先の環境の一覧を表示する() {
        let mut repl = Driver::new();
        let out = repl.feed(&[":env"]);
        // 切り替え先の行にも core があるので、名前だけでなく import まで含めて比べる。
        let current = format!("{}: ", repl.repl.eng().cfg());
        assert!(out.contains(&current), "{current:?} が無い: {out}");
        assert!(out.contains("切り替え先: core wide"), "{out}");
    }

    /// ja: 今の環境の名前で :env を実行すると、すでにその環境だと表示してエンジンを再起動しない
    #[story("G5")]
    #[test]
    fn 今の環境の名前で_env_を実行すると_すでにその環境だと表示してエンジンを再起動しない() {
        let mut repl = Driver::new();
        repl.feed(&["def stay := 1"]);
        let before = (repl.repl.eng().pid(), repl.repl.eng().generation());

        assert!(repl.feed(&[":env core"]).contains("すでに core"));
        let after = (repl.repl.eng().pid(), repl.repl.eng().generation());
        assert_eq!(after, before, "再起動した");
    }
}

mod 切り替えに失敗したとき {
    //! ja: 切り替えに失敗したとき
    use super::*;

    /// ja: 起動できない環境に :env で切り替えると、入力した宣言を元の環境に残す
    #[story("G4", "G5")]
    #[test]
    fn 起動できない環境に_env_で切り替えると_入力した宣言を元の環境に残す() {
        let mut repl = Driver::new();
        repl.feed(&["def typedHere := 42"]);
        only_core(&mut repl);
        let out = repl.feed(&[":env wide"]);

        assert!(out.contains("起動できなかった"), "{out}");
        // 元の環境に戻るときは新しい Engine を作る。:l したファイルの内容は preload で
        // 戻るが、対話で入力した宣言は再実行しないと消える。
        assert!(
            repl.feed(&["#eval typedHere"]).contains("42"),
            "入力した宣言が消えた"
        );
    }

    /// ja: エンジンを用意できない環境に :env で切り替えると、lake env の失敗を表示して今のエンジンを残す
    #[story("G4", "G5")]
    #[test]
    fn エンジンを用意できない環境に_env_で切り替えると_lake_env_の失敗を表示して今のエンジンを残す()
    {
        let mut repl = Driver::new();
        repl.feed(&["def typedHere := 42"]);
        let before = (repl.repl.eng().pid(), repl.repl.eng().generation());

        // lakefile を読めない Lake プロジェクトを project にすると、設定の確認は通り、
        // 準備の lake env が失敗する。
        let noproj = repl.tmp().join("noproj");
        std::fs::create_dir(&noproj).expect("mkdir");
        std::fs::write(noproj.join("lakefile.lean"), "this is not a lakefile\n").expect("write");
        add_env(
            &repl,
            &format!("\n[env.broken]\nproject = \"{}\"\n", noproj.display()),
        );
        let out = repl.feed(&[":env broken"]);

        assert!(out.contains("lake env"), "{out}");
        let after = (repl.repl.eng().pid(), repl.repl.eng().generation());
        assert_eq!(after, before, "エンジンを作り直した");
        assert!(repl.feed(&["typedHere"]).contains("42"));
    }

    /// ja: 切り替え先と元の環境のどちらも起動できないときに :env を実行すると、ループを抜けて理由を残す
    #[story("G4", "G5")]
    #[test]
    fn 切り替え先と元の環境のどちらも起動できないときに_env_を実行すると_ループを抜けて理由を残す()
    {
        // 環境が無いまま続けても、どの入力もエラーになるだけ。feed は true (ループを
        // 抜ける) を返して理由を `env_lost` に残し、端末 (cli) はこの理由を表示して
        // 終了する。
        let mut repl = Driver::new();
        no_boot(&mut repl);
        repl.feed_with("env", |r| assert!(r.feed(":env wide"), "ループを抜けない"));

        let why = repl.repl.env_lost().expect("理由が無い");
        assert!(why.contains("にも戻れなくなった"), "{why}");
    }

    /// ja: どの環境も起動できないときに端末で :env を実行すると、内部エラーにせずに理由を返してループを抜ける
    #[story("G4", "G5")]
    #[test]
    fn どの環境も起動できないときに端末で_env_を実行すると_内部エラーにせずに理由を返してループを抜ける()
     {
        // ループが想定外のエラーとして扱うと、環境が無いままセッションが続く。
        // cli::run は Mutex<Repl> を受け取るので、Driver を使わずに Repl を作る。
        let sb = sandbox();
        let table = load_config(&sb.ctx.config).expect("config");
        let cfg = resolve(&sb.ctx, None, None, &[], &table).expect("resolve");
        let out = Sink::default();
        let search = FakeSearch::default();
        let mut repl =
            Repl::new(&sb.ctx, cfg, None, Box::new(out), Box::new(search)).expect("起動できない");
        repl.eng_mut().set_hook(Some(Box::new(|stage| match stage {
            Stage::Before(obj) if fresh(obj) => Hooked::Kill,
            _ => Hooked::Pass,
        })));
        let repl = Mutex::new(repl);

        let mut lines = Script(vec![":env wide", ""].into_iter());
        let got = leani::cli::run(&repl, &mut lines);

        let why = got.expect_err("ループを抜けない");
        assert!(why.contains("にも戻れなくなった"), "{why}");
        repl.into_inner().expect("repl").close();
    }

    /// ja: 元の環境に戻る起動を Ctrl-C で中断すると、宣言を保留に残し、:restart でその宣言を再実行する
    #[story("A4", "G5")]
    #[test]
    fn 元の環境に戻る起動を_ctrl_c_で中断すると_宣言を保留に残し_restart_でその宣言を再実行する() {
        // 切り替え先の boot は失敗させ、元の環境に戻る boot は Ctrl-C で中断する。
        // 戻れなかったときと違って、環境を失った理由は無いのでセッションを続ける。
        let mut repl = Driver::new();
        repl.feed(&["def typedHere := 42"]);
        let mut boots = 0;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => {
                boots += 1;
                match boots {
                    1 => Hooked::Kill,
                    _ => Hooked::Interrupt,
                }
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed_with("env", |r| {
            assert!(!r.feed(":env wide"), "ループを抜けた");
        });

        assert!(out.contains("中断した"), "{out}");
        assert!(repl.repl.env_lost().is_none());
        assert_eq!(repl.repl.eng().unplayed(), ["def typedHere := 42"]);

        repl.unhook();
        assert!(repl.feed(&[":restart"]).contains("1 件を再実行"));
        assert!(repl.feed(&["typedHere"]).contains("42"));
    }

    /// ja: :time のあとで元の環境に戻る起動を Ctrl-C で中断すると、:time の設定を残す
    #[story("A3", "G5")]
    #[test]
    fn time_のあとで元の環境に戻る起動を_ctrl_c_で中断すると_time_の設定を残す() {
        let mut repl = Driver::new();
        repl.feed(&[":time"]);
        let mut boots = 0;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => {
                boots += 1;
                match boots {
                    1 => Hooked::Kill,
                    _ => Hooked::Interrupt,
                }
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed_with("env", |r| {
            assert!(!r.feed(":env wide"), "ループを抜けた");
        });

        assert!(out.contains("中断した"), "{out}");
        assert!(repl.repl.show_time(), ":time の設定が消えた");
    }

    /// ja: :l のあとで元の環境に戻る起動を Ctrl-C で中断すると、:restart でそのファイルを読み込み直す
    #[story("A4", "G5")]
    #[test]
    fn l_のあとで元の環境に戻る起動を_ctrl_c_で中断すると_restart_でそのファイルを読み込み直す() {
        let mut repl = Driver::new();
        let path = file(&repl, "lib.lean", "def libA := 10\n");
        repl.feed(&[&format!(":l {path}")]);
        let mut boots = 0;
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => {
                boots += 1;
                match boots {
                    1 => Hooked::Kill,
                    _ => Hooked::Interrupt,
                }
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed_with("env", |r| {
            assert!(!r.feed(":env wide"), "ループを抜けた");
        });
        assert!(out.contains("中断した"), "{out}");

        repl.unhook();
        let out = repl.feed(&[":restart"]);
        assert!(repl.feed(&["libA"]).contains("10"), "{out}");
    }

    /// ja: 元の環境のエンジンを用意するのを Ctrl-C で中断すると、宣言を保留だけに残す
    #[story("F1", "G5")]
    #[test]
    fn 元の環境のエンジンを用意するのを_ctrl_c_で中断すると_宣言を保留だけに残す() {
        // 切り替え先の boot を失敗させるときにフラグを立てると、元の環境に戻るときの
        // lean --version (Engine::new の中) が中断する。新しい Engine はできないので、
        // 終了させた前のエンジンが宣言の記録を持ったまま残る。
        let mut repl = Driver::new();
        repl.feed(&["def typedHere := 42"]);
        let flag = repl.interrupted();
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if fresh(obj) => {
                flag.store(true, SeqCst);
                Hooked::Kill
            }
            _ => Hooked::Pass,
        });
        let out = repl.feed(&[":env wide"]);

        assert!(out.contains("中断した"), "{out}");
        assert!(repl.declarations().is_empty(), "{out}");
        assert!(repl.repl.eng().env().is_none(), "{out}");
        assert_eq!(repl.repl.eng().unplayed(), ["def typedHere := 42"]);

        repl.unhook();
        let out = repl.feed(&[":restart"]);
        assert!(out.contains("1 件を再実行"), "{out}");
        assert_eq!(repl.declarations(), ["def typedHere := 42"]);
    }

    /// ja: 切り替えたあとの再実行を Ctrl-C で中断すると、再実行しなかった宣言の件数を表示して保留に残す
    #[story("F1", "G5")]
    #[test]
    fn 切り替えたあとの再実行を_ctrl_c_で中断すると_再実行しなかった宣言の件数を表示して保留に残す()
    {
        let mut repl = Driver::new();
        repl.feed(&["def carried := 1"]);

        interrupt_after_write(&mut repl, |o| cmd(o) == "def carried := 1");
        let out = repl.feed(&[":env wide"]);

        assert!(out.contains("再実行しなかった宣言: 1 件"), "{out}");
        assert_eq!(repl.repl.eng().unplayed(), ["def carried := 1"]);
    }
}

mod 切り替えが成功したとき {
    //! ja: 切り替えが成功したとき
    use super::*;

    /// ja: :env で切り替えると、入力した宣言を新しい環境に追加する
    #[story("G1", "G5")]
    #[test]
    fn env_で切り替えると_入力した宣言を新しい環境に追加する() {
        let mut repl = Driver::new();
        repl.feed(&["def carried := 42"]);
        let out = repl.feed(&[":env wide"]);

        // 切り替えが成功したときも、新しいエンジンには入力した宣言が無い。
        // 再実行しないと、入力した宣言が何も表示されずに消える。
        assert!(repl.feed(&["#eval carried"]).contains("42"), "{out}");
    }
}
