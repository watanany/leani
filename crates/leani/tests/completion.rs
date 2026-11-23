//! Tab 補完。問い合わせ回数は差し込み口で数える (時間で測ると結果が安定しないため)。
//!
//! Mathlib には定数が 47 万件あり、1 回の問い合わせに 1 秒かかる。名前空間ごとに
//! まとめて取得してキャッシュし、宣言を実行するたびにキャッシュを捨てないことが要点。

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use common::{Driver, cmd, die_once, sandbox};
use leani::engine::{Hooked, Stage};
use leani::repl::META_NAMES;
use leani_core::pure::meta_names;
use leani_core::queries::COMPLETE_QUERY;
use leani_read::complete::candidates;
use leani_read::config::config_envs;
use leani_read::places::Ctx;
use serde_json::json;
use story::story;

/// 定数を全件たどる問い合わせを数える差し込み口を入れる。重いのはこの問い合わせだけ。
fn count_chunk_queries(repl: &mut Driver) -> Arc<AtomicUsize> {
    let head = COMPLETE_QUERY.split("%s").next().unwrap_or("").to_string();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    repl.hook(move |stage| {
        if let Stage::Before(obj) = stage
            && cmd(obj).starts_with(&head)
        {
            seen.fetch_add(1, SeqCst);
        }
        Hooked::Pass
    });
    count
}

/// PATH とカレントディレクトリを、決まったファイルだけがある場所にした `Ctx`。
/// ディレクトリは `Ctx` と同じ寿命で持つ。
fn place() -> (Ctx, tempfile::TempDir) {
    let sb = sandbox();
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).expect("mkdir");
    for name in ["leanfoo", "leanbar"] {
        let file = bin.join(name);
        fs::write(&file, "").expect("write");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    fs::write(bin.join("leannoexec"), "").expect("write");
    fs::write(dir.path().join("notes.lean"), "").expect("write");
    fs::write(dir.path().join("notes.md"), "").expect("write");
    let mut ctx = sb.ctx;
    ctx.cwd = dir.path().to_string_lossy().into_owned();
    ctx.path = bin.to_string_lossy().into_owned();
    (ctx, dir)
}

/// 候補の文字列。定数名の候補は常に Nat.succ を返す。
fn completions_in(ctx: &Ctx, text: &str, envs: &dyn Fn() -> Vec<String>) -> Vec<String> {
    let mut got: Vec<String> = candidates(
        ctx,
        text,
        &mut |_| vec!["Nat.succ".to_string()],
        envs,
        &META_NAMES,
    )
    .into_iter()
    .map(|c| c.text)
    .collect();
    got.sort();
    got
}

/// `place` の場所での候補。
fn completions(text: &str) -> Vec<String> {
    let (ctx, _dir) = place();
    completions_in(&ctx, text, &Vec::new)
}

/// 候補の (文字列, 置き換える範囲の先頭) と、問い合わせた prefix。
fn asked(text: &str, names: Vec<String>) -> (Vec<(String, usize)>, Vec<String>) {
    let (ctx, _dir) = place();
    let mut prefixes = Vec::new();
    let got = candidates(
        &ctx,
        text,
        &mut |prefix| {
            prefixes.push(prefix.to_string());
            names.clone()
        },
        &Vec::new,
        &META_NAMES,
    );
    (
        got.into_iter().map(|c| (c.text, c.start)).collect(),
        prefixes,
    )
}

mod 端末の_tab_補完 {
    //! ja: 端末の Tab 補完
    use super::*;

    /// ja: #check Nat.suc には、カーソルの前の名前 Nat.suc だけを置き換える候補を返す
    #[story("D1")]
    #[test]
    fn check_nat_suc_には_カーソルの前の名前_nat_suc_だけを置き換える候補を返す() {
        let text = "#check Nat.suc";
        let (got, prefixes) = asked(text, vec!["Nat.succ".to_string()]);
        assert_eq!(prefixes, ["Nat.suc"]);
        assert_eq!(
            got,
            [("Nat.succ".to_string(), text.len() - "Nat.suc".len())]
        );
    }
}

mod 略記の_tab_補完 {
    //! ja: 略記の Tab 補完
    use super::*;

    /// ja: 略記の途中で終わる入力には、その略記を記号に置き換える候補だけを返す
    #[story("C8")]
    #[test]
    fn 略記の途中で終わる入力には_その略記を記号に置き換える候補だけを返す() {
        let text = "theorem x : p \\alp";
        let (got, _) = asked(text, vec!["Nat.succ".to_string()]);
        assert_eq!(got, [("α".to_string(), text.len() - "\\alp".len())]);
    }

    /// ja: 略記の途中で終わる入力では、定数名を問い合わせない
    #[story("C8")]
    #[test]
    fn 略記の途中で終わる入力では_定数名を問い合わせない() {
        let (_, prefixes) = asked("\\to", Vec::new());
        assert!(prefixes.is_empty(), "{prefixes:?}");
    }

    /// ja: :t と :! の引数の末尾にある略記には、記号の候補を返す
    #[story("C8")]
    #[test]
    fn t_と_の引数の末尾にある略記には_記号の候補を返す() {
        // space はどこでも略記を変換する。Tab も同じ範囲で変換する。
        assert!(completions(":t p \\to").contains(&"→".to_string()));
        assert!(completions(":! echo \\to").contains(&"→".to_string()));
    }
}

mod shell_コマンドの_tab_補完 {
    //! ja: shell コマンドの Tab 補完
    use super::*;

    /// ja: 最初の語には、PATH にある実行できるコマンドを候補に返す
    #[story("B5")]
    #[test]
    fn 最初の語には_path_にある実行できるコマンドを候補に返す() {
        assert_eq!(completions(":! leanf"), ["oo"]);
        assert_eq!(completions(":!lean"), ["bar", "foo"]);
    }

    /// ja: 最初の語より後ろでは、ファイルのパスを候補に返す
    #[story("B5")]
    #[test]
    fn 最初の語より後ろでは_ファイルのパスを候補に返す() {
        assert_eq!(completions(":! cat notes."), ["lean", "md"]);
        assert_eq!(completions(":! cat bin/leanf"), ["oo"]);
    }

    /// ja: slash を含む最初の語には、ファイルのパスを候補に返す
    #[story("B5")]
    #[test]
    fn slash_を含む最初の語には_ファイルのパスを候補に返す() {
        assert_eq!(completions(":! ./notes.l"), ["ean"]);
    }

    /// ja: PATH に同じディレクトリが 2 回あると、同じコマンドの候補を 1 つだけ返す
    #[story("B5")]
    #[test]
    fn path_に同じディレクトリが_2_回あると_同じコマンドの候補を_1_つだけ返す() {
        let (mut ctx, _dir) = place();
        ctx.path = format!("{0}:{0}", ctx.path);
        assert_eq!(completions_in(&ctx, ":! leanf", &Vec::new), ["oo"]);
    }

    /// ja: tab のあとの語には、ファイルのパスを候補に返す
    #[story("B5")]
    #[test]
    fn tab_のあとの語には_ファイルのパスを候補に返す() {
        assert_eq!(completions(":! cat\tnotes."), ["lean", "md"]);
    }

    /// ja: 引用符の中の空白かエスケープした空白のあとには、空白を含むファイル名の残りを候補に返す
    #[story("B5")]
    #[test]
    fn 引用符の中の空白かエスケープした空白のあとには_空白を含むファイル名の残りを候補に返す() {
        let (ctx, dir) = place();
        fs::write(dir.path().join("my notes.lean"), "").expect("write");
        assert_eq!(
            completions_in(&ctx, ":! cat \"my no", &Vec::new),
            ["tes.lean"]
        );
        assert_eq!(
            completions_in(&ctx, ":! cat my\\ no", &Vec::new),
            ["tes.lean"]
        );
    }

    /// ja: 引用符の外では、空白を含むファイル名の候補の空白をエスケープする
    #[story("B5")]
    #[test]
    fn 引用符の外では_空白を含むファイル名の候補の空白をエスケープする() {
        let (ctx, dir) = place();
        fs::write(dir.path().join("my notes.lean"), "").expect("write");
        assert_eq!(
            completions_in(&ctx, ":! cat my", &Vec::new),
            ["\\ notes.lean"]
        );
    }

    /// ja: 定数名の形をした shell コマンドの引数には、定数名の候補を返さない
    #[story("B5")]
    #[test]
    fn 定数名の形をした_shell_コマンドの引数には_定数名の候補を返さない() {
        assert!(completions(":! cat Nat.su").is_empty());
    }
}

mod コマンドの_tab_補完 {
    //! ja: コマンドの Tab 補完
    use super::*;

    /// ja: : で始まる語には、HELP に載っているコマンド名を候補に返す
    #[story("H1")]
    #[test]
    fn で始まる語には_help_に載っているコマンド名を候補に返す() {
        assert_eq!(completions(":re"), ["reload", "reset", "restart"]);
        assert_eq!(completions(":"), *META_NAMES);
    }

    /// ja: HELP の文字列からは、英字のコマンド名だけを取り出す
    #[story("H1")]
    #[test]
    fn help_の文字列からは_英字のコマンド名だけを取り出す() {
        let help_text = "  :t, :type <expr>  型\n  :{ ... :}  囲む\n  :! <cmd>\n(:l で読む)";
        assert_eq!(meta_names(help_text), ["l", "t", "type"]);
    }

    /// ja: :l の後には、lean ファイルとディレクトリだけを候補に返す
    #[story("B4")]
    #[test]
    fn l_の後には_lean_ファイルとディレクトリだけを候補に返す() {
        assert_eq!(completions(":l notes."), ["lean"]);
        assert_eq!(completions(":load "), ["bin", "notes.lean"]);
    }

    /// ja: :save の後には、lean ファイルのパスだけを候補に返す
    #[story("B3")]
    #[test]
    fn save_の後には_lean_ファイルのパスだけを候補に返す() {
        assert_eq!(completions(":save no"), ["tes.lean"]);
    }

    /// ja: :env の後には、環境の名前を候補に返す
    #[story("G5")]
    #[test]
    fn env_の後には_環境の名前を候補に返す() {
        let (ctx, _dir) = place();
        let envs = || vec!["mathlib".to_string(), "plain".to_string()];
        assert_eq!(completions_in(&ctx, ":env ", &envs), ["mathlib", "plain"]);
        assert_eq!(completions_in(&ctx, ":env ma", &envs), ["mathlib"]);
    }

    /// ja: 設定ファイルを TOML として読めなければ、環境の名前を 1 つも返さない
    #[story("G5")]
    #[test]
    fn 設定ファイルを_toml_として読めなければ_環境の名前を_1_つも返さない() {
        let sb = sandbox();
        fs::write(&sb.ctx.config, "default = \"core\"\n[env\n").expect("write");
        assert!(config_envs(&sb.ctx).is_empty());
    }

    /// ja: :t の後には、定数名を候補に返す
    #[story("D1")]
    #[test]
    fn t_の後には_定数名を候補に返す() {
        assert_eq!(completions(":t Nat.su"), ["Nat.succ"]);
    }
}

mod 名前空間ごとのキャッシュ {
    //! ja: 名前空間ごとのキャッシュ
    use super::*;

    /// ja: 同じ名前空間の名前を続けて補完すると、定数を 1 回だけ問い合わせる
    #[story("D1")]
    #[test]
    fn 同じ名前空間の名前を続けて補完すると_定数を_1_回だけ問い合わせる() {
        let mut repl = Driver::new();
        let asked = count_chunk_queries(&mut repl);
        assert!(
            repl.repl
                .complete_names("Nat.suc")
                .contains(&"Nat.succ".to_string())
        );
        assert_eq!(asked.load(SeqCst), 1);
        repl.repl.complete_names("Nat.succ_l");
        repl.repl.complete_names("Nat.ad");
        assert_eq!(asked.load(SeqCst), 1, "同じ単位の候補を取得し直している");
    }

    /// ja: 別の名前空間の名前を補完すると、定数を問い合わせ直す
    #[story("D1")]
    #[test]
    fn 別の名前空間の名前を補完すると_定数を問い合わせ直す() {
        let mut repl = Driver::new();
        let asked = count_chunk_queries(&mut repl);
        repl.repl.complete_names("Nat.suc");
        repl.repl.complete_names("List.ma");
        assert_eq!(asked.load(SeqCst), 2);
    }

    /// ja: 宣言を実行したあとに同じ名前を補完すると、定数を問い合わせ直さない
    #[story("D1")]
    #[test]
    fn 宣言を実行したあとに同じ名前を補完すると_定数を問い合わせ直さない() {
        let mut repl = Driver::new();
        repl.repl.complete_names("Nat.suc");
        repl.feed(&["def myOwnHelper := 1"]);
        // 構文の判定にも query を使うので、宣言を実行したあとから数える。
        // 環境が変わると open の一覧を問い合わせ直すが、定数を全件たどらないので
        // 数えない。
        let asked = count_chunk_queries(&mut repl);
        repl.repl.complete_names("Nat.suc");
        assert_eq!(asked.load(SeqCst), 0, "宣言のたびに取得し直している");
    }

    /// ja: 名前空間を 2 つ open したあとに補完すると、定数を 1 回だけ問い合わせる
    #[story("D1", "D5")]
    #[test]
    fn 名前空間を_2_つ_open_したあとに補完すると_定数を_1_回だけ問い合わせる() {
        let mut repl = Driver::new();
        repl.feed(&["open Lean", "open Nat"]);
        let asked = count_chunk_queries(&mut repl);
        repl.repl.complete_names("Json.pa");
        assert_eq!(asked.load(SeqCst), 1);
    }
}

mod 候補 {
    //! ja: 候補
    use super::*;

    /// ja: :undo で宣言を取り消すと、その宣言の名前を候補から外す
    #[story("D1", "F2")]
    #[test]
    fn undo_で宣言を取り消すと_その宣言の名前を候補から外す() {
        // 宣言を実行したあとに問い合わせると、その宣言の名前もキャッシュに入る。
        let mut repl = Driver::new();
        repl.feed(&["def myUndone.helper := 1"]);
        let got = repl.repl.complete_names("myUndone.he");
        assert_eq!(got, ["myUndone.helper"]);
        repl.feed(&[":undo"]);
        assert!(repl.repl.complete_names("myUndone.he").is_empty());
    }

    /// ja: :undo のあとに同じ数の宣言を足すと、取り消した名前を外して足した名前を返す
    #[story("D1", "F2")]
    #[test]
    fn undo_のあとに同じ数の宣言を足すと_取り消した名前を外して足した名前を返す() {
        // 宣言の数が同じなので、数だけを比べると前の名前を使い続ける。
        let mut repl = Driver::new();
        repl.feed(&["def myGone.helper := 1"]);
        assert_eq!(repl.repl.complete_names("myGone.he"), ["myGone.helper"]);
        repl.feed(&[":undo", "def myKept := 2"]);
        assert!(repl.repl.complete_names("myGone.he").is_empty());
        assert_eq!(repl.repl.complete_names("myKep"), ["myKept"]);
    }

    /// ja: :undo のあとに定数の問い合わせが失敗すると、取り消した名前を候補に返さない
    #[story("D1", "F2")]
    #[test]
    fn undo_のあとに定数の問い合わせが失敗すると_取り消した名前を候補に返さない() {
        // キャッシュを使えないときに問い合わせ直しに失敗しても、前の環境の名前を返さない。
        let mut repl = Driver::new();
        repl.feed(&["def myLost.helper := 1"]);
        assert_eq!(repl.repl.complete_names("myLost.he"), ["myLost.helper"]);
        repl.feed(&[":undo"]);
        let head = COMPLETE_QUERY.split("%s").next().unwrap_or("").to_string();
        repl.hook(move |stage| match stage {
            Stage::Before(obj) if cmd(obj).starts_with(&head) => Hooked::Reply(json!({})),
            _ => Hooked::Pass,
        });
        assert!(repl.repl.complete_names("myLost.he").is_empty());
    }

    /// ja: 宣言のあとに :reset を実行すると、その宣言の名前を候補に返さない
    #[story("D1", "F2")]
    #[test]
    fn 宣言のあとに_reset_を実行すると_その宣言の名前を候補に返さない() {
        let mut repl = Driver::new();
        repl.feed(&["def myReset.helper := 1"]);
        let got = repl.repl.complete_names("myReset.he");
        assert_eq!(got, ["myReset.helper"]);
        repl.feed(&[":reset"]);
        assert!(repl.repl.complete_names("myReset.he").is_empty());
    }

    /// ja: 宣言を実行したあとに補完すると、その宣言の名前を返す
    #[story("D1")]
    #[test]
    fn 宣言を実行したあとに補完すると_その宣言の名前を返す() {
        let mut repl = Driver::new();
        repl.feed(&["def myOwnHelper := 1"]);
        assert_eq!(repl.repl.complete_names("myOwnH"), ["myOwnHelper"]);
    }

    /// ja: 名前が 1 文字のときに補完すると、エンジンに問い合わせずに空の一覧を返す
    #[story("D1")]
    #[test]
    fn 名前が_1_文字のときに補完すると_エンジンに問い合わせずに空の一覧を返す() {
        // Mathlib だと `C` だけで 7.5 万件になる。leani は問い合わせもしない。
        let mut repl = Driver::new();
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = asked.clone();
        repl.hook(move |stage| {
            if let Stage::Before(_) = stage {
                seen.fetch_add(1, SeqCst);
            }
            Hooked::Pass
        });
        assert!(repl.repl.complete_names("N").is_empty());
        assert_eq!(asked.load(SeqCst), 0);
    }
}

mod エンジンが異常終了したあとの_tab_補完 {
    //! ja: エンジンが異常終了したあとの Tab 補完
    use super::*;

    /// ja: 補完するとエンジンを再起動せずに空の候補を返し、次の入力で再起動して宣言を残す
    #[story("D1", "F1")]
    #[test]
    fn 補完するとエンジンを再起動せずに空の候補を返し_次の入力で再起動して宣言を残す() {
        // Tab 補完は行編集の途中で呼ばれる。そこで再起動すると、再起動の表示が
        // 入力の行に混ざり、証明モードなどの状態も失われる。
        let mut repl = Driver::new();
        repl.feed(&["def survivor := 9"]);
        let generation = repl.repl.eng().generation();
        die_once(&mut repl, |_| true);

        let mut names = Vec::new();
        let out = repl.ask(|r| names = r.complete_names("Nat.suc"));

        assert!(!out.contains("再起動"), "{out}");
        assert_eq!(repl.repl.eng().generation(), generation, "補完で再起動した");
        assert!(names.is_empty(), "{names:?}");

        let out = repl.feed(&["survivor"]);
        assert!(out.contains("再起動する"), "{out}");
        assert!(out.contains('9'), "{out}");
    }
}

mod open_した名前空間 {
    //! ja: open した名前空間
    use super::*;

    /// ja: 名前空間を open すると、その名前空間を省いた名前を候補に返す
    #[story("D5")]
    #[test]
    fn 名前空間を_open_すると_その名前空間を省いた名前を候補に返す() {
        let mut repl = Driver::new();
        repl.feed(&["open Lean"]);
        assert!(
            repl.repl
                .complete_names("Json.pa")
                .contains(&"Json.parse".to_string())
        );
    }

    /// ja: 名前空間を open していなければ、名前空間を省いた名前を候補に返さない
    #[story("D5")]
    #[test]
    fn 名前空間を_open_していなければ_名前空間を省いた名前を候補に返さない() {
        let mut repl = Driver::new();
        assert!(repl.repl.complete_names("Json.pa").is_empty());
    }

    /// ja: open X in を実行したあとは、名前空間を省いた名前を候補に返さない
    #[story("D5")]
    #[test]
    fn open_x_in_を実行したあとは_名前空間を省いた名前を候補に返さない() {
        let mut repl = Driver::new();
        repl.feed(&["open Lean in #check 1"]);
        assert!(repl.repl.complete_names("Json.pa").is_empty());
    }

    /// ja: hiding を付けて open すると、隠した名前を外し、ほかの名前を返す
    #[story("D5")]
    #[test]
    fn hiding_を付けて_open_すると_隠した名前を外し_ほかの名前を返す() {
        let mut repl = Driver::new();
        repl.feed(&["open Lean hiding Json"]);
        let names = repl.repl.complete_names("Js");
        assert!(!names.contains(&"Json".to_string()), "{names:?}");
        assert!(names.contains(&"JsonNumber".to_string()), "{names:?}");
    }

    /// ja: 別の名前を隠して 2 回 open すると、どちらの名前も返す
    #[story("D5")]
    #[test]
    fn 別の名前を隠して_2_回_open_すると_どちらの名前も返す() {
        // 2 回目の open Lean は JsonNumber だけを隠すので、Json はソースに書ける。
        let mut repl = Driver::new();
        repl.feed(&["open Lean hiding Json", "open Lean hiding JsonNumber"]);
        let names = repl.repl.complete_names("Js");
        assert!(names.contains(&"Json".to_string()), "{names:?}");
        assert!(names.contains(&"JsonNumber".to_string()), "{names:?}");
    }

    /// ja: 名前を指定して open すると、指定した名前だけを名前空間を省いて返す
    #[story("D5")]
    #[test]
    fn 名前を指定して_open_すると_指定した名前だけを名前空間を省いて返す() {
        let mut repl = Driver::new();
        repl.feed(&["open Nat (succ_le_succ)"]);
        let names = repl.repl.complete_names("succ_le");
        assert!(names.contains(&"succ_le_succ".to_string()), "{names:?}");
        assert!(!names.contains(&"succ_le_of_lt".to_string()), "{names:?}");
    }

    /// ja: open すると、protected でない名前だけを名前空間を省いて返す
    #[story("D5")]
    #[test]
    fn open_すると_protected_でない名前だけを名前空間を省いて返す() {
        // Nat.add_comm は protected なので `open Nat` しても add_comm とは書けない。
        let mut repl = Driver::new();
        repl.feed(&["open Nat"]);
        assert!(
            !repl
                .repl
                .complete_names("add_com")
                .contains(&"add_comm".to_string())
        );
        assert!(
            repl.repl
                .complete_names("succ_le_s")
                .contains(&"succ_le_succ".to_string())
        );
    }

    /// ja: namespace を実行すると、その名前空間の名前を、名前空間を省いて返す
    #[story("D5")]
    #[test]
    fn namespace_を実行すると_その名前空間の名前を_名前空間を省いて返す() {
        let mut repl = Driver::new();
        repl.feed(&["namespace Lean.Json"]);
        assert!(
            repl.repl
                .complete_names("pars")
                .contains(&"parse".to_string())
        );
    }
}
