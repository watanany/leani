//! 端末が関わる部分だけ。pty 越しに本物の行編集をテストする。
//!
//! ここはエンジンの層よりさらに時間がかかるので、端末なしで確認できるものは置かない。

mod common;

use std::time::{Duration, Instant};

use common::pty::{PROMPT, Terminal, WIDE_PROMPT, piped, shows, spawn_piped};
use story::story;

mod 行編集 {
    //! ja: 行編集
    use super::*;

    /// ja: 幅 80 桁の端末に 74 文字を入力すると、プロンプトの色を数えずに、折り返さずにカーソルを 78 桁目に置く
    #[story("C3")]
    #[test]
    fn 幅_80_桁の端末に_74_文字を入力すると_プロンプトの色を数えずに_折り返さずにカーソルを_78_桁目に置く()
     {
        // 数えていると折り返す位置がずれ、履歴から呼び出した行を Backspace で
        // 消せなくなる。80 桁のうちプロンプトが 3 桁を使う。
        let mut term = Terminal::open(80, None, "");
        let (row, _) = term.cursor();
        term.type_keys(&"a".repeat(74));
        term.settle(0.2);
        assert_eq!(term.cursor().0, row, "74 桁で折り返している");
        assert_eq!(term.cursor().1, 77, "{}", term.cursor_line());
    }

    /// ja: Ctrl-P で呼び出した行を Backspace で直して送ると、直した行の値を表示する
    #[story("C3")]
    #[test]
    fn ctrl_p_で呼び出した行を_backspace_で直して送ると_直した行の値を表示する() {
        let mut term = Terminal::start();
        term.line("1 + 100");
        term.type_keys("\x10"); // Ctrl-P
        term.settle(0.2);
        assert!(term.cursor_line().contains("1 + 100"));
        term.type_keys("\x7f\x7f\x7f1"); // 100 を消して 1 に
        term.settle(0.2);
        let line = term.cursor_line();
        assert!(line.trim_end().ends_with("1 + 1"), "{line}");
        let out = term.line("");
        assert!(shows(&out, "2"), "{out}");
    }

    /// ja: 入力途中の行で Ctrl-C を押すと、^C を表示してその行を捨てる
    #[story("F4")]
    #[test]
    fn 入力途中の行で_ctrl_c_を押すと_c_を表示してその行を捨てる() {
        let mut term = Terminal::start();
        term.type_keys("def half : Nat");
        term.settle(0.2);
        assert!(term.cursor_line().contains("def half"));
        term.type_keys("\x03");
        assert!(term.wait_prompt(PROMPT, 30).contains("^C"));
        let out = term.line("1 + 1");
        assert!(shows(&out, "2"), "入力途中の内容が残っている: {out}");
    }

    /// ja: 入力途中のブロックで Ctrl-D を押すと、ブロックを実行し、2 回目で終了する
    #[story("C6")]
    #[test]
    fn 入力途中のブロックで_ctrl_d_を押すと_ブロックを実行し_2_回目で終了する() {
        // reedline は空の行でだけ Ctrl-D を返すので、` | ` の空の行で押す。
        // ブロックを実行したあとは入力途中ではないので、もう一度押すと終了する。
        let mut term = Terminal::start();
        for one in ["#eval", "  41 + 1"] {
            term.type_keys(&format!("{one}\r"));
            term.wait_prompt("|", 20);
        }
        term.type_keys("\x04");
        let out = term.wait_prompt(PROMPT, 40);
        assert!(shows(&out, "42"), "{out}");
        term.type_keys("\x04");
        assert!(term.wait_exit(10), "もう一度 Ctrl-D を押しても終了しない");
    }

    /// ja: 行編集の無い端末で Ctrl-D を押すと、入力途中のブロックを実行して次の入力を読む
    #[story("C6", "F4")]
    #[test]
    fn 行編集の無い端末で_ctrl_d_を押すと_入力途中のブロックを実行して次の入力を読む() {
        // 端末の Ctrl-D は 1 回だけ read を 0 で返す。パイプの終わりとは違い、
        // そのあとも入力を読める。
        let mut term = Terminal::with(&[], false);
        for one in ["#eval", "  41 + 1"] {
            term.type_keys(&format!("{one}\r"));
            term.wait_prompt("|", 20);
        }
        term.type_keys("\x04");
        let out = term.wait_prompt(PROMPT, 40);
        assert!(shows(&out, "42"), "{out}");
        let out = term.line("1 + 1");
        assert!(shows(&out, "2"), "Ctrl-D のあとに入力を読まない: {out}");
    }

    /// ja: 評価中に Ctrl-C を押すと、評価を中断し、エンジンを再起動してそれまでの宣言を再実行する
    #[story("A4")]
    #[test]
    fn 評価中に_ctrl_c_を押すと_評価を中断し_エンジンを再起動してそれまでの宣言を再実行する() {
        let mut term = Terminal::start();
        term.line("def before := 5");
        // 評価が始まってから中断する。評価の前 (完結判定の途中など) に中断すると、
        // 確かめたいエンジンの中断にならない。
        let mark = term.dir.path().join("started");
        term.type_keys(&format!(
            "#eval do IO.FS.writeFile \"{}\" \"\"; IO.sleep 60000\r",
            mark.display()
        ));
        let t0 = Instant::now();
        while !mark.exists() {
            assert!(t0.elapsed() < Duration::from_secs(30), "評価が始まらない");
            term.settle(0.1);
        }
        term.type_keys("\x03");
        let out = term.wait_prompt(PROMPT, 60);
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "中断しても止まらず、評価が最後まで実行された"
        );
        assert!(out.contains("エンジンを再起動する"), "{out}");
        // 再起動したエンジンに宣言を再実行していなければ、before は無い。
        let out = term.line("before");
        assert!(shows(&out, "5"), "{out}");
    }

    /// ja: Ctrl-C で入力途中のブロックを捨てたあと Ctrl-P を押すと、捨てた行を呼び出す
    #[story("C3", "F3")]
    #[test]
    fn ctrl_c_で入力途中のブロックを捨てたあと_ctrl_p_を押すと_捨てた行を呼び出す() {
        // Ctrl-C で捨てるのは入力バッファであって、確定した行の記録ではない。
        // 長い宣言の途中で入力を間違えても、ユーザーに全体を入力し直させない。
        let mut term = Terminal::start();
        term.type_keys("def typo : Nat -> Nat\r");
        term.wait_prompt("|", 20);
        term.type_keys("\x03");
        term.wait_prompt(PROMPT, 30);
        term.type_keys("\x10"); // Ctrl-P
        term.settle(0.2);
        assert!(term.cursor_line().contains("def typo : Nat -> Nat"));
    }
}

mod 略記の入力 {
    //! ja: 略記の入力
    use super::*;

    /// ja: 略記のあとに space を入力すると、記号に変換して space を残す
    #[story("C5")]
    #[test]
    fn 略記のあとに_space_を入力すると_記号に変換して_space_を残す() {
        // 確定に使った space を入力から消すと `a \to b` が `a →b` になり、ユーザーは
        // 記号を入力するたびに space を追加で入力することになる。
        let mut term = Terminal::start();
        term.type_keys("#check Nat \\to Nat");
        term.settle(0.2);
        let line = term.cursor_line();
        assert!(line.contains("#check Nat → Nat"), "{line}");
        assert!(term.line("").contains("Nat → Nat : Type"));
    }

    /// ja: 略記のあとに Tab を押すと、記号に変換して空白を入れない
    #[story("C8")]
    #[test]
    fn 略記のあとに_tab_を押すと_記号に変換して空白を入れない() {
        // `(· .succ)` では Lean が読めないので、記号のすぐあとに続けられるようにする。
        let mut term = Terminal::start();
        term.type_keys("#check (\\.\t.succ : Nat \\to\t)");
        term.settle(0.2);
        let line = term.cursor_line();
        assert!(line.contains("#check (·.succ : Nat →)"), "{line}");
    }

    /// ja: Tab の候補を開いたまま略記のあとに space を入力すると、記号に変換して space を残す
    #[story("C5")]
    #[test]
    fn tab_の候補を開いたまま略記のあとに_space_を入力すると_記号に変換して_space_を残す() {
        let mut term = Terminal::start();
        term.type_keys("#check Nat.su\t");
        let end = Instant::now() + Duration::from_secs(30);
        while !term.screen_text().contains("Nat.sub") {
            assert!(Instant::now() < end, "{}", term.screen_text());
            term.settle(0.2);
        }
        term.type_keys("\\to ");
        term.settle(0.2);
        let line = term.cursor_line();
        assert!(line.contains("#check Nat.su→ "), "{line}");
    }

    /// ja: 略記でない名前のあとで Tab を押すと、名前を補完する
    #[story("C8", "D1")]
    #[test]
    fn 略記でない名前のあとで_tab_を押すと_名前を補完する() {
        let mut term = Terminal::start();
        term.type_keys("#check Nat.suc\t");
        let end = Instant::now() + Duration::from_secs(30);
        while !term.cursor_line().contains("Nat.succ") {
            assert!(Instant::now() < end, "{}", term.cursor_line());
            term.settle(0.2);
        }
    }
}

mod 履歴 {
    //! ja: 履歴
    use super::*;

    /// ja: 複数行のブロックを実行すると、行を改行でつないだ 1 件を履歴に保存する
    #[story("C3", "F3")]
    #[test]
    fn 複数行のブロックを実行すると_行を改行でつないだ_1_件を履歴に保存する() {
        let mut term = Terminal::start();
        term.block(&["def merged : Nat -> Nat", "  | 0 => 1", "  | _ => 2"]);
        let entries = term.saved_history();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].matches('\n').count(), 2, "{:?}", entries[0]);
    }

    /// ja: :{ と :} で囲んだブロックを実行すると、:{ と :} を含めた 1 件を履歴に保存する
    #[story("C3", "F3")]
    #[test]
    fn と_で囲んだブロックを実行すると_と_を含めた_1_件を履歴に保存する() {
        let mut term = Terminal::start();
        explicit_block(&mut term);
        let entries = term.saved_history();
        assert_eq!(
            entries,
            vec![":{\n#eval match 1 with\n  | 0 => \"zero\"\n\n  | _ => \"other\"\n:}".to_string()],
        );
    }

    /// ja: :{ と :} で囲んだブロックのあとに Ctrl-P を押してから Enter を押すと、ブロック全体を 1 つの入力として送る
    #[story("C3")]
    #[test]
    fn と_で囲んだブロックのあとに_ctrl_p_を押してから_enter_を押すと_ブロック全体を_1_つの入力として送る()
     {
        let mut term = Terminal::start();
        explicit_block(&mut term);
        term.type_keys("\x10");
        term.settle(0.2);
        // 空行で区切って送っていたら、`| 0 => "zero"` までの式がエラーになる。
        let out = term.line_until("", PROMPT, 40);
        assert!(out.contains("\"other\""), "{out}");
        assert!(!out.contains("Missing cases"), "{out}");
    }

    /// 空行を含む式を、`:{` と `:}` で囲んで実行する。
    fn explicit_block(term: &mut Terminal) {
        for one in [
            ":{",
            "#eval match 1 with",
            "  | 0 => \"zero\"",
            "",
            "  | _ => \"other\"",
        ] {
            term.type_keys(&format!("{one}\r"));
            term.wait_prompt("|", 20);
        }
        term.line(":}");
    }

    /// ja: ブロックのあとに Ctrl-P を 1 回押してから Enter を押すと、ブロック全体を呼び出して 1 つの入力として送る
    #[story("C3")]
    #[test]
    fn ブロックのあとに_ctrl_p_を_1_回押してから_enter_を押すと_ブロック全体を呼び出して_1_つの入力として送る()
     {
        let mut term = Terminal::start();
        term.block(&["def merged : Nat -> Nat", "  | 0 => 1", "  | _ => 2"]);
        term.type_keys("\x10");
        term.settle(0.2);
        // 入力したときの行は画面に残っているので、カーソルのある行とその上を見る。
        let screen = term.screen_text();
        let tail: Vec<&str> = screen.lines().rev().take(3).collect();
        assert!(tail[0].contains("| _ => 2"), "{screen}");
        assert!(tail[2].contains("def merged"), "{screen}");
        // 行単位で送っていたら 1 行目だけがエラーになる。
        assert!(
            term.line_until("", PROMPT, 40)
                .contains("already been declared")
        );
    }

    /// ja: ディレクトリを含まない履歴のパスで入力すると、前回の履歴のあとに追記する
    #[story("F3")]
    #[test]
    fn ディレクトリを含まない履歴のパスで入力すると_前回の履歴のあとに追記する() {
        // LEANI_HISTORY=history のような相対パスだと親のディレクトリが "" になる。
        // そのまま作ろうとすると失敗し、履歴の読み込みごとスキップされる。
        // 読み込めていない履歴に 1 行目を書き込むので、前回までの履歴がすべて消える。
        let mut term = Terminal::open(
            80,
            Some("bare-history"),
            "\n# 2026-01-01 00:00:00.000000\n+def old := 1\n",
        );
        term.line("1 + 1");
        assert_eq!(term.saved_history(), ["def old := 1", "1 + 1"]);
    }

    /// ja: 入力のあとで leani を SIGKILL で止めると、その入力が履歴に残っている
    #[story("F3")]
    #[test]
    fn 入力のあとで_leani_を_sigkill_で止めると_その入力が履歴に残っている() {
        // 入力を確定するたびに追記しているので、どう終了しても履歴は残る。
        let mut term = Terminal::start();
        term.line("1 + 2");
        term.line("3 + 4");
        term.close(true);
        assert_eq!(term.saved_history(), ["1 + 2", "3 + 4"]);
    }
}

mod 環境の切り替え {
    //! ja: 環境の切り替え
    use super::*;

    /// ja: :env で環境を切り替えると、プロンプトをその環境に設定したプロンプトに変える
    #[story("G5")]
    #[test]
    fn env_で環境を切り替えると_プロンプトをその環境に設定したプロンプトに変える() {
        let mut term = Terminal::start();
        term.type_keys(":env wide\r");
        term.wait_prompt(WIDE_PROMPT, 90);
        // 入力の行にも 3.14 があるので、Float の表示の形で見る。
        assert!(
            term.line_until("(3.14 : Float)", WIDE_PROMPT, 60)
                .contains("3.140000")
        );
    }
}

mod 外部コマンド {
    //! ja: 外部コマンド
    use super::*;

    /// ja: 外部コマンドの実行中に Ctrl-C を押すと、^C を表示し、それまでの宣言を残す
    #[story("F4")]
    #[test]
    fn 外部コマンドの実行中に_ctrl_c_を押すと_c_を表示し_それまでの宣言を残す() {
        // 子プロセスは同じプロセスグループにいるので、Ctrl-C のシグナルは
        // leani にも届く。
        // そこで leani が終了すると、それまでに実行した宣言をすべて失う。
        let mut term = Terminal::start();
        term.line("def keepBang : Nat := 41");
        term.type_keys(":! sleep 30\r");
        term.settle(0.2);
        term.type_keys("\x03");
        assert!(term.wait_prompt(PROMPT, 30).contains("^C"));
        assert!(
            term.line("keepBang + 1").contains("42"),
            "セッションが終了した"
        );
    }
}

mod pager {
    //! ja: pager
    use super::*;

    /// ja: pager のコマンドが失敗したときに :abbrev を実行すると、一覧をそのまま表示する
    #[story("C7")]
    #[test]
    fn pager_のコマンドが失敗したときに_abbrev_を実行すると_一覧をそのまま表示する() {
        let mut term = Terminal::with(&[("MANPAGER", "false")], true);
        let out = term.line(":abbrev");
        assert!(out.contains("α"), "{out}");
    }

    /// ja: pager のコマンドが無いときに :abbrev を実行すると、一覧をそのまま表示する
    #[story("C7")]
    #[test]
    fn pager_のコマンドが無いときに_abbrev_を実行すると_一覧をそのまま表示する() {
        let missing = "leani-no-such-pager";
        let mut term = Terminal::with(&[("MANPAGER", missing), ("PAGER", missing)], true);
        // 一覧が画面より長いときだけ pager を使う。
        let out = term.line(":abbrev");
        assert!(out.contains("α"), "{out}");
    }
}

mod 端末でない入力 {
    //! ja: 端末でない入力
    //!
    //! パイプで渡したとき。
    use super::*;

    /// ja: UTF-8 で読めないバイトの行を含む入力を渡すと、その前後の行を実行する
    #[story("F4")]
    #[test]
    fn utf_8_で読めないバイトの行を含む入力を渡すと_その前後の行を実行する() {
        // 読めないバイトで異常終了すると、読み込み済みの入力も一緒に消えて後続の行
        // まで失われる。leani は読めないバイトを置き換えて渡し、Lean の構文エラー
        // として報告させる。
        let dir = tempfile::tempdir().expect("tempdir");
        let out = piped(
            b"def keepPipe : Nat := 41\n\xff\xfe\nkeepPipe + 1\n",
            dir.path(),
            &[],
        );
        assert!(out.contains("42"), "{out}");
    }

    /// ja: 末尾に空行の無い入力を渡すと、最後のブロックを実行する
    #[story("F4")]
    #[test]
    fn 末尾に空行の無い入力を渡すと_最後のブロックを実行する() {
        // 最後のブロックは、空行で確定する前に EOF になる。
        let dir = tempfile::tempdir().expect("tempdir");
        let out = piped(b"#eval\n  41 + 1\n", dir.path(), &[]);
        assert!(shows(&out, "42"), "{out}");
    }

    /// ja: lean ファイルを引数にして leani を起動すると、そのファイルの宣言を読み込む
    #[story("B4")]
    #[test]
    fn lean_ファイルを引数にして_leani_を起動すると_そのファイルの宣言を読み込む() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("given.lean");
        std::fs::write(&path, "def given := 12\n").expect("write");
        let out = piped(b"given + 1\n", dir.path(), &[&path.to_string_lossy()]);
        assert!(out.contains("13"), "{out}");
    }
}

mod 計算中に_leani_を止めるシグナル {
    //! ja: 計算中に leani を止めるシグナル
    //!
    //! エンジンは Ctrl-C が届かないように別のセッションで動くので、端末を閉じても
    //! SIGHUP はエンジンに届かない。計算中のエンジンは stdin が閉じたことにも
    //! 気づかないので、leani が止めないと残り続ける。
    use std::io::{BufRead, BufReader, Write};
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;

    use nix::sys::signal::{Signal, kill, killpg};
    use nix::unistd::Pid;

    use super::*;

    /// ja: SIGTERM を受けると、終了し、計算中のエンジンのプロセスを残さない
    #[story("F5")]
    #[test]
    fn sigterm_を受けると_終了し_計算中のエンジンのプロセスを残さない() {
        assert_stops_engine(Signal::SIGTERM);
    }

    /// ja: SIGHUP を受けると、終了し、計算中のエンジンのプロセスを残さない
    #[story("F5")]
    #[test]
    fn sighup_を受けると_終了し_計算中のエンジンのプロセスを残さない() {
        assert_stops_engine(Signal::SIGHUP);
    }

    /// 終わらない `#eval` を実行させてから `leani` に `sig` を送り、エンジンの
    /// プロセスグループが無くなることを確かめる。
    fn assert_stops_engine(sig: Signal) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut leani = spawn_piped(dir.path(), &[]);
        let mut stdin = leani.stdin.take().expect("stdin");
        let stdout = leani.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        // 先に結果の出る式を実行して、エンジンが動いていることを確かめる。端末で
        // ないときも、結果はプロンプトと同じ行に出る。
        stdin.write_all(b"#eval 40 + 2\n\n").expect("write");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("40 + 2 の結果が出ない")
            .ends_with("> 42")
        {}
        stdin
            .write_all(b"partial def spin (n : Nat) : Nat := spin (n + 1)\n\n#eval spin 0\n\n")
            .expect("write");
        thread::sleep(Duration::from_secs(1));
        let group = engine_group(leani.id());
        kill(Pid::from_raw(leani.id().cast_signed()), sig).expect("kill");
        leani.wait().expect("wait");
        let left = (0..100).all(|_| {
            thread::sleep(Duration::from_millis(100));
            killpg(group, None).is_ok()
        });
        // 残ったプロセスは、確かめたあとで止める。
        let _ = killpg(group, Signal::SIGKILL);
        assert!(!left, "エンジンのプロセスグループ {group} が残っている");
    }

    /// `leani` の子プロセスのうち、エンジンのプロセスグループ。エンジンは別の
    /// セッションで動くので、グループの番号は子プロセスの pid と同じになる。
    fn engine_group(leani: u32) -> Pid {
        let out = Command::new("pgrep")
            .args(["-P", &leani.to_string()])
            .output()
            .expect("pgrep");
        let pids = String::from_utf8_lossy(&out.stdout);
        let pid = pids
            .lines()
            .next()
            .and_then(|l| l.trim().parse::<i32>().ok())
            .expect("エンジンのプロセスが無い");
        Pid::from_raw(pid)
    }
}
