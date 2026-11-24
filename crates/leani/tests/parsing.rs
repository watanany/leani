//! 入力をどう解釈するかを決める純粋関数と、読み取りのテスト。端末もエンジンも
//! 使わないのでミリ秒で終わる。

use leani::{boot, search};
use leani_core::abbrev::{
    ABBREV, abbrev_candidates, abbrev_head, abbrev_lookup, abbrev_table, cell_width, expand_abbrev,
};
use leani_core::pure::{self, PAIRS, Style};
use leani_core::queries::{BLOCK_OPEN, DECL_NAME, INCOMPLETE};
use leani_core::switch::{self, Booted, Next, Switch};
use leani_core::types::{EngineFault, Json, Kind, Proof, SearchError, State, Target};
use leani_read::args::{Args, parse_args};
use leani_read::config::{self, EnvConfig};
use leani_read::places::Ctx;
use proptest::prelude::*;
use serde_json::json;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use story::story;
use test_strategy::proptest;

// ----------------------------------------------- property test のデータ

/// 括弧が閉じている文字列。中身は Lean のコードに似せてあるが、
/// テストに必要なのは括弧の閉じ方だけ。
fn balanced_src() -> impl Strategy<Value = String> {
    let leaf = prop::sample::select(vec!["", "x", "exact rfl", "simp only"]).prop_map(String::from);
    leaf.prop_recursive(4, 8, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| a + &b),
            (prop::sample::select(PAIRS.to_vec()), inner)
                .prop_map(|((open, close), x)| format!("{open}{x}{close}")),
        ]
    })
}

fn closer() -> impl Strategy<Value = char> {
    prop::sample::select(PAIRS.iter().map(|(_, close)| *close).collect::<Vec<_>>())
}

/// sorry の前後に置く行。コメントや文字列の中に "sorry" を書いた行を混ぜてある。
const DECOYS: [&str; 5] = [
    "",
    "def f : True := by",
    "-- sorry はここにもある",
    "\"sorry\"",
    "  rfl",
];

fn decoys() -> impl Strategy<Value = Vec<&'static str>> {
    prop::collection::vec(prop::sample::select(DECOYS.to_vec()), 0..=4)
}

/// エンジンが PANIC したときのメッセージ。2 行目以降はバックトレース。
const PANIC: &str = "PANIC at Foo.bar Foo:1:2: oops\nbacktrace:\n  ...";

/// ヘッダ部分のデータ。import、コメント、本体と、import に見えるが import ではない行。
const HEADERS: [&str; 14] = [
    "import Std",
    "import Lean.Elab",
    "  import Mathlib",
    "import",
    "import Foo -- メモ",
    "module",
    "public import Lean",
    "public meta import all Qux",
    "-- import Bar",
    "/- ここから",
    "import Baz",
    "ここまで -/",
    "",
    "def a := 1",
];

fn abbrev_keys() -> impl Strategy<Value = &'static str> {
    prop::sample::select(ABBREV.keys().map(String::as_str).collect::<Vec<_>>())
}

mod 継続行の判定 {
    //! ja: 継続行の判定
    //!
    //! 単独では入力になりえない行を見分ける。
    use super::*;

    /// ja: インデントした行を前の行の続きと判定する
    #[story("C1")]
    #[test]
    fn インデントした行を前の行の続きと判定する() {
        for line in ["  | 0 => 0", "\tfoo", "  bar"] {
            assert!(pure::continues(line), "継続にならない: {line:?}");
        }
    }

    /// ja: 行頭がパイプの行を前の行の続きと判定する
    #[story("C1")]
    #[test]
    fn 行頭がパイプの行を前の行の続きと判定する() {
        // `|` で始まる command も tactic も Lean には無い。
        assert!(pure::continues("| zero => rfl"));
    }

    /// ja: インデントもパイプも無い行を単独の入力と判定する
    #[story("A1", "C1")]
    #[test]
    fn インデントもパイプも無い行を単独の入力と判定する() {
        for line in ["def f := 1", "#eval 1", "", "x + 1"] {
            assert!(!pure::continues(line), "継続にされた: {line:?}");
        }
    }
}

mod 続きを待つ行 {
    //! ja: 続きを待つ行
    //!
    //! 完結していても次の行がありうる構文。
    use super::*;

    /// ja: where、with、do、by で終わる行を、続きを待つ行と判定する
    #[story("C1")]
    #[test]
    fn where_with_do_by_で終わる行を_続きを待つ行と判定する() {
        for line in [
            "structure P where",
            "induction n with",
            "def f := do",
            "theorem t : True := by",
        ] {
            assert!(BLOCK_OPEN.is_match(line), "待たない: {line:?}");
        }
    }

    /// ja: where や by を語の一部として含むだけの行は、待たない行と判定する
    #[story("C1")]
    #[test]
    fn where_や_by_を語の一部として含むだけの行は_待たない行と判定する() {
        for line in ["def where_ := 1", "#eval byte", "def f := 1"] {
            assert!(!BLOCK_OPEN.is_match(line), "余計に待つ: {line:?}");
        }
    }
}

mod パーサからの応答 {
    //! ja: パーサからの応答
    //!
    //! 「まだ途中」という応答だけを継続とみなす。
    use super::*;

    /// ja: 入力途中だという応答を、次の行を待つと判定する
    #[story("C1")]
    #[test]
    fn 入力途中だという応答を_次の行を待つと判定する() {
        assert!(INCOMPLETE.is_match("<input>:1:5: unexpected end of input"));
        assert!(INCOMPLETE.is_match("unterminated comment"));
    }

    /// ja: 閉じていない raw 文字列か名前のエスケープの応答を、次の行を待つと判定する
    #[story("C6")]
    #[test]
    fn 閉じていない_raw_文字列か名前のエスケープの応答を_次の行を待つと判定する() {
        assert!(INCOMPLETE.is_match("<input>:1:9: unterminated raw string literal"));
        assert!(INCOMPLETE.is_match("<input>:1:8: unterminated identifier escape"));
    }

    /// ja: 入力途中ではないエラーの応答を、待たずに送ると判定する
    #[story("C1")]
    #[test]
    fn 入力途中ではないエラーの応答を_待たずに送ると判定する() {
        assert!(!INCOMPLETE.is_match("unknown identifier 'foo'"));
    }
}

mod タクティクの提案 {
    //! ja: タクティクの提案
    //!
    //! exact? や simp? は結果を "Try this:" として返す。
    use super::*;

    /// ja: 提案から [apply] の印を除いたタクティクを返す
    #[story("E2")]
    #[test]
    fn 提案から_apply_の印を除いたタクティクを返す() {
        let found = pure::try_this(&[
            json!({"severity": "info", "data": "Try this:\n  [apply] exact Nat.le_refl n"}),
        ]);
        assert_eq!(found.as_deref(), Some("exact Nat.le_refl n"));
    }

    /// ja: 折り返した提案から、すべての行を返す
    #[story("E2")]
    #[test]
    fn 折り返した提案から_すべての行を返す() {
        // pretty printer が 100 桁前後で折り返す。1 行目だけ取り出すと
        // `simp only [a, b,` になり、それが完成した証明として表示されてしまう。
        let found = pure::try_this(&[json!({
            "severity": "info",
            "data": "Try this:\n  [apply] simp only [aaa, bbb,\n    ccc, ddd]",
        })]);
        assert_eq!(found.as_deref(), Some("simp only [aaa, bbb,\n  ccc, ddd]"));
    }

    /// ja: Try this と同じ行に書いた提案を返す
    #[story("E2")]
    #[test]
    fn try_this_と同じ行に書いた提案を返す() {
        let found = pure::try_this(&[json!({"data": "Try this: exact Nat.le_refl n"})]);
        assert_eq!(found.as_deref(), Some("exact Nat.le_refl n"));
    }

    /// ja: 括弧が合わない提案を閉じていないと判定し、合う提案を閉じていると判定する
    #[story("E2")]
    #[test]
    fn 括弧が合わない提案を閉じていないと判定し_合う提案を閉じていると判定する() {
        // スクリプトに追加する前の最後の確認。途中で切ると必ず括弧が合わなくなる。
        assert!(pure::balanced("simp only [aaa, bbb]"));
        assert!(pure::balanced("exact ⟨foo (bar x), rfl⟩"));
        assert!(!pure::balanced("simp only [aaa, bbb,"));
        assert!(!pure::balanced("exact foo)"));
        assert!(!pure::balanced("exact ⟨foo]"));
    }

    /// ja: 括弧が閉じたどの 2 つの文字列でも、連結した文字列を閉じていると判定し、閉じ括弧を 1 つ足した文字列を閉じていないと判定する
    #[story("E2")]
    #[proptest]
    fn 括弧が閉じたどの_2_つの文字列でも_連結した文字列を閉じていると判定し_閉じ括弧を_1_つ足した文字列を閉じていないと判定する(
        #[strategy(balanced_src())] a: String,
        #[strategy(balanced_src())] b: String,
        #[strategy(closer())] close: char,
    ) {
        // 例では 5 通りしか書けない。閉じた文字列を文法から生成して、連結しても
        // 閉じたままであることと、閉じ括弧を 1 つ足すと必ず閉じなくなることを確認する。
        let joined = format!("{a}{b}");
        let extra = format!("{a}{close}");
        prop_assert!(pure::balanced(&a));
        prop_assert!(pure::balanced(&joined));
        prop_assert!(!pure::balanced(&extra));
    }

    /// ja: 提案の無いメッセージにも空の一覧にも None を返す
    #[story("E2")]
    #[test]
    fn 提案の無いメッセージにも空の一覧にも_none_を返す() {
        let done = json!({"severity": "info", "data": "goals accomplished"});
        assert_eq!(pure::try_this(&[done]), None);
        assert_eq!(pure::try_this(&[]), None);
    }
}

mod 宣言の名前の取り出し {
    //! ja: 宣言の名前の取り出し
    //!
    //! ユーザーが実行した宣言を補完の候補に追加するために使う。
    use super::*;

    fn names(src: &str) -> Vec<&str> {
        DECL_NAME
            .captures_iter(src)
            .filter_map(|m| m.get(1).map(|g| g.as_str()))
            .collect()
    }

    /// ja: 修飾子や属性が付いた宣言でも、その名前を返す
    #[story("D1")]
    #[test]
    fn 修飾子や属性が付いた宣言でも_その名前を返す() {
        let cases = [
            ("def foo := 1", "foo"),
            ("theorem bar (n : Nat) : n = n := rfl", "bar"),
            ("@[simp] private noncomputable def baz : Nat := 0", "baz"),
            ("structure Point where\n  x : Nat", "Point"),
        ];
        for (src, want) in cases {
            assert_eq!(names(src), [want], "取れない: {src:?}");
        }
    }

    /// ja: 宣言でない入力には名前を返さない
    #[story("D1")]
    #[test]
    fn 宣言でない入力には名前を返さない() {
        assert!(names("#eval 1 + 1").is_empty());
    }
}

mod 環境を変えないコマンドだけの入力 {
    //! ja: 環境を変えないコマンドだけの入力
    //!
    //! 宣言のログに残すかどうかを決めるために使う。
    use super::*;

    /// ja: #eval と #check だけの入力には true を返す
    #[story("F2")]
    #[test]
    fn eval_と_check_だけの入力には_true_を返す() {
        let cases = [
            "#eval 1 + 1",
            "#check Nat.succ",
            "-- メモ\n#eval [1, 2]\n  |>.length",
            "/- メモ\n-/\n#print axioms foo\n#reduce 2 + 2",
        ];
        for src in cases {
            assert!(pure::only_queries(src), "true にならない: {src:?}");
        }
    }

    /// ja: 宣言か知らないコマンドを含む入力、閉じないコメントを含む入力、コマンドの無い入力には false を返す
    #[story("F2")]
    #[test]
    fn 宣言か知らないコマンドを含む入力_閉じないコメントを含む入力_コマンドの無い入力には_false_を返す()
     {
        let cases = [
            "def x := 1",
            "#eval 1\ndef x := 1",
            "#guard_msgs in\ndef x := 1",
            "#check_x 1",
            "#eval 1 /- 閉じない",
            "",
            "-- メモ",
        ];
        for src in cases {
            assert!(!pure::only_queries(src), "false にならない: {src:?}");
        }
    }
}

mod コメントだけの入力 {
    //! ja: コメントだけの入力
    //!
    //! コメントだけの入力を Lean に送ると unexpected end of input になるので、送らずに捨てる。
    use super::*;

    /// ja: 行コメントとブロックコメントと空行だけの入力には true を返す
    #[story("C9")]
    #[test]
    fn 行コメントとブロックコメントと空行だけの入力には_true_を返す() {
        let cases = [
            "-- メモ",
            "  -- メモ\n\n-- 2 行目",
            "/- メモ\n  続き -/",
            "/- a -/ -- b",
        ];
        for src in cases {
            assert!(pure::only_comments(src), "true にならない: {src:?}");
        }
    }

    /// ja: コードか doc コメントか閉じないブロックコメントを含む入力には false を返す
    #[story("C9")]
    #[test]
    fn コードか_doc_コメントか閉じないブロックコメントを含む入力には_false_を返す() {
        let cases = [
            "-- メモ\ndef x := 1",
            "/-- doc -/\ndef x := 1",
            "/-! モジュールの doc -/",
            "/- メモ\n-/ def x := 1",
            "/- 閉じない",
        ];
        for src in cases {
            assert!(!pure::only_comments(src), "false にならない: {src:?}");
        }
    }
}

mod 補完する名前の切り出し {
    //! ja: 補完する名前の切り出し
    use super::*;

    /// ja: 区切り文字の直後から名前を切り出し、. では区切らない
    #[story("D1")]
    #[test]
    fn 区切り文字の直後から名前を切り出し_では区切らない() {
        assert_eq!(pure::name_start("#check (Nat.suc"), "#check (".len());
        assert_eq!(pure::name_start("Nat.suc"), 0, "`.` で区切った");
    }

    /// ja: 名前の前に記号があれば、記号の後ろから名前を切り出す
    #[story("D1")]
    #[test]
    fn 名前の前に記号があれば_記号の後ろから名前を切り出す() {
        // `@` や `¬` の直後から名前を補完する。区切り文字の一覧に無い記号を名前に
        // 含めると、`@Nat.su` を `@Nat.su` という名前として問い合わせ、候補が出ない。
        for (text, before) in [
            ("@Nat.su", "@"),
            ("¬Nat.su", "¬"),
            ("f ∘ Nat.su", "f ∘ "),
            ("x+Nat.su", "x+"),
            ("λx", "λ"),
            ("#check ⟨Nat.su", "#check ⟨"),
        ] {
            assert_eq!(pure::name_start(text), before.len(), "{text}");
        }
        // 名前に使える文字では区切らない。
        for text in ["Nat.succ_le'", "x₁", "List.map!", "α.β", "ℕ"] {
            assert_eq!(pure::name_start(text), 0, "{text}");
        }
        // `«` で囲んだ部分は名前の一部。閉じていなくても、カーソルまでを名前にする。
        assert_eq!(pure::name_start("#check Foo.«ba"), "#check ".len());
        assert_eq!(pure::name_start("(Foo.«a b».ba"), "(".len());
    }

    /// ja: 名前の前に Lean の名前に使えない文字があれば、その文字の後ろから名前を切り出す
    #[story("D1")]
    #[test]
    fn 名前の前に_lean_の名前に使えない文字があれば_その文字の後ろから名前を切り出す() {
        // Lean の名前に使える文字は、Unicode の英数字より狭い。漢字や全角の英字を
        // 名前に含めると、`定理Nat.su` を 1 つの名前として問い合わせ、候補が出ない。
        for (text, before) in [("定理Nat.su", "定理"), ("①x", "①"), ("Ａx", "Ａ")] {
            assert_eq!(pure::name_start(text), before.len(), "{text}");
        }
        for text in ["café", "Ω₁", "𝔽"] {
            assert_eq!(pure::name_start(text), 0, "{text}");
        }
    }

    /// ja: とても長い名前でも、スタックを使い切らずに名前の先頭を返す
    #[story("D1")]
    #[test]
    fn とても長い名前でも_スタックを使い切らずに名前の先頭を返す() {
        assert_eq!(pure::name_start(&"a".repeat(1_000_000)), 0);
        assert_eq!(pure::name_start(&"«a»".repeat(300_000)), 0);
    }

    /// ja: どの区切りの記号のあとに置いたどの名前も、そのまま切り出す
    #[story("D1")]
    #[proptest]
    fn どの区切りの記号のあとに置いたどの名前も_そのまま切り出す(
        #[strategy(prop::sample::select(vec!["@", "¬", "(", "⟨", " ", "+", "λ", "∘", "↦", "\""]))]
        sep: &'static str,
        #[strategy("[A-Za-zα-κμ-ω_][A-Za-z0-9_'!?.₀-₉]{0,8}")] name: String,
    ) {
        let text = format!("x{sep}{name}");
        prop_assert_eq!(&text[pure::name_start(&text)..], name.as_str());
    }
}

mod 補完の候補をまとめて取得する単位 {
    //! ja: 補完の候補をまとめて取得する単位
    //!
    //! 名前空間があればそこまで、無ければ先頭 2 文字。
    use super::*;

    /// ja: 名前空間のある名前には、名前空間の . までを返す
    #[story("D1")]
    #[test]
    fn 名前空間のある名前には_名前空間の_までを返す() {
        assert_eq!(pure::name_chunk("Nat.suc"), "Nat.");
        assert_eq!(
            pure::name_chunk("MeasureTheory.integral_"),
            "MeasureTheory."
        );
    }

    /// ja: 名前空間の無い名前には先頭 2 文字を返す
    #[story("D1")]
    #[test]
    fn 名前空間の無い名前には先頭_2_文字を返す() {
        // Mathlib では 1 文字だと `C` で 7.5 万件になるので、単位を広げすぎない。
        assert_eq!(pure::name_chunk("Contin"), "Co");
    }
}

mod lean_の文字列リテラル {
    //! ja: Lean の文字列リテラル
    use super::*;

    /// ja: どの文字列からも、Lean が読めるエスケープだけを使ったリテラルを作る
    #[story("C1")]
    #[proptest]
    fn どの文字列からも_lean_が読めるエスケープだけを使ったリテラルを作る(
        #[strategy("[\\x00-\\x1f\\x7f\\\\\"aあ]{0,12}")] s: String,
    ) {
        // Lean の文字列は \b や \f を受け付けない。読めないエスケープを書くと
        // 完結の判定がエラーになり、式を宣言として送ってしまう。
        let escape = regex::Regex::new(r#"\\(?:[\\"ntr]|u[0-9a-f]{4})"#).expect("正規表現");
        let lit = pure::lean_str(&s);
        let body = lit
            .strip_prefix('"')
            .and_then(|l| l.strip_suffix('"'))
            .expect("引用符で囲む");
        let rest = escape.replace_all(body, "");
        prop_assert!(
            !rest.contains(['\\', '"']) && !rest.chars().any(char::is_control),
            "{lit}"
        );
    }
}

mod エンジンの出力の_json {
    //! ja: エンジンの出力の JSON
    //!
    //! 問い合わせの結果はエンジンの出力の最後の行にある。
    use super::*;

    /// ja: 出力の最後の行を JSON として読んで返す
    #[story("D1", "C1")]
    #[test]
    fn 出力の最後の行を_json_として読んで返す() {
        let got = pure::last_json(Some("宣言が出力した行\n{\"a\": [1]}\n"));
        assert_eq!(got, Some(json!({"a": [1]})));
    }

    /// ja: 出力が無いか、空白だけか、最後の行が JSON でなければ None を返す
    #[story("D1", "C1")]
    #[test]
    fn 出力が無いか_空白だけか_最後の行が_json_でなければ_none_を返す() {
        for out in [
            None,
            Some(""),
            Some("  \n"),
            Some("{\"a\": 1}\n途中で切れた {"),
        ] {
            assert_eq!(pure::last_json(out), None, "{out:?}");
        }
    }
}

mod 入力が完結したかの判定 {
    //! ja: 入力が完結したかの判定
    //!
    //! パーサの応答 (JSON) だけを見て、送り方と状態を決める。
    use super::*;

    /// ja: command として読める入力を、完結した command と判定する
    #[story("A1", "C1")]
    #[test]
    fn command_として読める入力を_完結した_command_と判定する() {
        let probe = json!({"cmd": {"ok": true}, "term": {"ok": false, "err": "x"}});
        assert_eq!(pure::classify(Some(&probe)), (State::Complete, Kind::Cmd));
    }

    /// ja: term としてしか読めない入力を、完結した term と判定する
    #[story("A1")]
    #[test]
    fn term_としてしか読めない入力を_完結した_term_と判定する() {
        let probe = json!({"cmd": {"ok": false, "err": "x"}, "term": {"ok": true}});
        assert_eq!(pure::classify(Some(&probe)), (State::Complete, Kind::Term));
    }

    /// ja: command として読むと途中で終わる入力は、続きを待つと判定する
    #[story("C1")]
    #[test]
    fn command_として読むと途中で終わる入力は_続きを待つと判定する() {
        let probe = json!({
            "cmd": {"ok": false, "err": "<input>:1:9: unexpected end of input"},
            "term": {"ok": false, "err": "<input>:1:3: unexpected token"},
        });
        assert_eq!(pure::classify(Some(&probe)), (State::More, Kind::Cmd));
    }

    /// ja: command としても term としても読めない入力は、より先まで読めたほうのエラーと判定する
    #[story("C1")]
    #[test]
    fn command_としても_term_としても読めない入力は_より先まで読めたほうのエラーと判定する() {
        let probe = json!({
            "cmd": {"ok": false, "err": "<input>:1:2: unexpected token"},
            "term": {"ok": false, "err": "<input>:1:7: unexpected token"},
        });
        assert_eq!(pure::classify(Some(&probe)), (State::Err, Kind::Term));
    }

    /// ja: パーサの応答が無ければ、command のエラーと判定する
    #[story("C1")]
    #[test]
    fn パーサの応答が無ければ_command_のエラーと判定する() {
        // leani の推測でエラーを作らない。command として送る。
        assert_eq!(pure::classify(None), (State::Err, Kind::Cmd));
    }

    /// ja: 証明モードでは、タクティクの列として読めるかで完結、途中、エラーを判定する
    #[story("E1")]
    #[test]
    fn 証明モードでは_タクティクの列として読めるかで完結_途中_エラーを判定する() {
        let ok = json!({"tac": {"ok": true}});
        assert_eq!(pure::classify_tac(Some(&ok)), (State::Complete, Kind::Tac));
        let more = json!({"tac": {"ok": false, "err": "unexpected end of input"}});
        assert_eq!(pure::classify_tac(Some(&more)), (State::More, Kind::Tac));
        assert_eq!(pure::classify_tac(None), (State::Err, Kind::Tac));
    }

    /// ja: インデントした行で終わるブロックは空行を待ち、1 行の入力は待たないと判定する
    #[story("C1")]
    #[test]
    fn インデントした行で終わるブロックは空行を待ち_1_行の入力は待たないと判定する() {
        assert!(pure::block_continues(
            &["def f", "  | 0 => 0"],
            "def f\n  | 0 => 0"
        ));
        assert!(!pure::block_continues(&["def f := 1"], "def f := 1"));
    }
}

mod 評価できない理由 {
    //! ja: 評価できない理由
    //!
    //! #eval のエラー文から、評価できない理由を取り出す。
    use super::*;

    /// ja: Repr のインスタンスが無いというエラーには、Repr を含む理由を返す
    #[story("A2")]
    #[test]
    fn repr_のインスタンスが無いというエラーには_repr_を含む理由を返す() {
        let blob = "Could not synthesize a `ToExpr`, `Repr`, or `ToString` instance";
        assert!(pure::not_evaluable_reason(blob).is_some_and(|why| why.contains("Repr")));
    }

    /// ja: noncomputable にするよう勧めるエラーには、noncomputable を含む理由を返す
    #[story("A2")]
    #[test]
    fn noncomputable_にするよう勧めるエラーには_noncomputable_を含む理由を返す() {
        let blob = "failed to compile definition, consider marking it as 'noncomputable'";
        assert!(pure::not_evaluable_reason(blob).is_some_and(|why| why.contains("noncomputable")));
    }

    /// ja: 評価できないことを表すエラーでなければ None を返す
    #[story("A2")]
    #[test]
    fn 評価できないことを表すエラーでなければ_none_を返す() {
        assert_eq!(pure::not_evaluable_reason("Unknown identifier `x`"), None);
    }
}

mod do_の外の_action {
    //! ja: do の外の action
    use super::*;

    /// ja: do の外に action を書いたというエラーを、do の外の action と判定する
    #[story("A1")]
    #[test]
    fn do_の外に_action_を書いたというエラーを_do_の外の_action_と判定する() {
        let blob = "Nested action `← f` must be nested inside a `do` expression.";
        assert!(pure::nested_action(blob));
    }

    /// ja: ほかのエラーを、do の外の action ではないと判定する
    #[story("A1")]
    #[test]
    fn ほかのエラーを_do_の外の_action_ではないと判定する() {
        assert!(!pure::nested_action("Unknown identifier `x`"));
    }
}

mod エラー位置の範囲 {
    //! ja: エラー位置の範囲
    //!
    //! メッセージの位置を、送ったソースの座標からその行の中に収める。
    use super::*;

    /// ja: #eval で包んでずれた行と桁を戻した範囲を返す
    #[story("A5")]
    #[test]
    fn eval_で包んでずれた行と桁を戻した範囲を返す() {
        let m = json!({"pos": {"line": 2, "column": 6}, "endPos": {"line": 2, "column": 9}});
        // #eval で 1 行 2 桁ずらして送っているので、元のソースでは 1 行 4 桁。
        assert_eq!(pure::span(&m, &["foo bar"], 1, 2), Some((1, 4, 3)));
    }

    /// ja: 文字列の中で始まる行では、行だけを戻し、桁は戻さない
    #[story("A5")]
    #[test]
    fn 文字列の中で始まる行では_行だけを戻し_桁は戻さない() {
        // 2 行目は文字列の中で始まるので、`#eval` に包むときに空白を足していない。
        // そのため、桁はずれていない。
        let m = json!({"pos": {"line": 3, "column": 3}, "endPos": {"line": 3, "column": 5}});
        assert_eq!(pure::span(&m, &["f \"a", "b\".xy"], 1, 2), Some((2, 3, 2)));
    }

    /// ja: 位置が行の外なら None を返す
    #[story("A5")]
    #[test]
    fn 位置が行の外なら_none_を返す() {
        let m = json!({"pos": {"line": 9, "column": 0}});
        assert_eq!(pure::span(&m, &["foo"], 0, 0), None);
    }

    /// ja: 範囲の幅を行の長さに収めて返す
    #[story("A5")]
    #[test]
    fn 範囲の幅を行の長さに収めて返す() {
        let m = json!({"pos": {"line": 1, "column": 1}, "endPos": {"line": 1, "column": 99}});
        assert_eq!(pure::span(&m, &["abc"], 0, 0), Some((1, 1, 2)));
    }

    /// ja: 全角文字を 2 桁と数えて、キャレットの位置と長さを決める
    #[story("A5")]
    #[test]
    fn 全角文字を_2_桁と数えて_キャレットの位置と長さを決める() {
        // 端末では全角文字が 2 桁を占めるので、文字の数だけずらすとキャレットが
        // 左にずれる。
        assert_eq!(pure::caret_pad("あい x", 3), " ".repeat(5));
        assert_eq!(pure::caret_len("x := あいう", 5, 3), 6);
        assert_eq!(pure::caret_len("abc", 1, 2), 2);
    }

    /// ja: キャレットの前のタブを、空白にせずタブのまま残す
    #[story("A5")]
    #[test]
    fn キャレットの前のタブを_空白にせずタブのまま残す() {
        // タブの幅は端末が決めるので、同じ位置にタブを置けば列がそろう。
        assert_eq!(pure::caret_pad("\tfoo bar", 5), "\t    ");
    }
}

mod レスポンスの切り出し {
    //! ja: レスポンスの切り出し
    //!
    //! 空行で区切られた JSON を、受信し終えた分だけ取り出す。
    use super::*;

    /// ja: 空行が届く前は None を返す
    #[story("A1")]
    #[test]
    fn 空行が届く前は_none_を返す() {
        assert_eq!(pure::first_response("{\"env\": 1}"), None);
    }

    /// ja: 空行が届いたら、その前の JSON を読んで返す
    #[story("A1")]
    #[test]
    fn 空行が届いたら_その前の_json_を読んで返す() {
        assert_eq!(
            pure::first_response("{\"env\": 1}\n\n"),
            Some(json!({"env": 1}))
        );
    }

    /// ja: 文字列の値に空行を含む JSON を、その値のまま読む
    #[story("A1")]
    #[test]
    fn 文字列の値に空行を含む_json_を_その値のまま読む() {
        let buf = "{\"messages\": [{\"data\": \"a\\n\\nb\"}]}\n\n";
        let got = pure::first_response(buf).expect("レスポンスを読めない");
        assert_eq!(got["messages"][0]["data"], "a\n\nb");
    }

    /// ja: JSON でない行のあとに JSON と空行が届いたら、JSON でない行を飛ばして JSON を読んで返す
    #[story("F4")]
    #[test]
    fn json_でない行のあとに_json_と空行が届いたら_json_でない行を飛ばして_json_を読んで返す() {
        // 飛ばさないと、どの空行で切っても JSON として読めず、応答を待ち続ける。
        for buf in [
            "hello\n{\"env\": 1}\n\n",
            "hello\n\n{\"env\": 1}\n\n",
            "{oops\n\n{\"env\": 1}\n\n",
        ] {
            assert_eq!(
                pure::first_response(buf),
                Some(json!({"env": 1})),
                "{buf:?}"
            );
        }
    }
}

mod エンジンの_panic {
    //! ja: エンジンの PANIC
    //!
    //! エンジンが PANIC したかを、レスポンスのメッセージから判定する。
    use super::*;

    /// ja: PANIC したレスポンスには、バックトレースを除いた PANIC の行を返す
    #[story("F1")]
    #[test]
    fn panic_したレスポンスには_バックトレースを除いた_panic_の行を返す() {
        let resp = json!({"messages": [
            {"severity": "info", "data": "1"},
            {"severity": "info", "data": PANIC},
        ]});
        assert_eq!(
            pure::panic_line(&resp).as_deref(),
            Some("PANIC at Foo.bar Foo:1:2: oops")
        );
    }

    /// ja: 同じメッセージの中で PANIC の前に出力があっても、PANIC の行を返す
    #[story("F1")]
    #[test]
    fn 同じメッセージの中で_panic_の前に出力があっても_panic_の行を返す() {
        let resp = json!({"messages": [{"severity": "info", "data": format!("42\n{PANIC}")}]});
        assert_eq!(
            pure::panic_line(&resp).as_deref(),
            Some("PANIC at Foo.bar Foo:1:2: oops")
        );
    }

    /// ja: PANIC の無いレスポンスにも、メッセージの無いレスポンスにも None を返す
    #[story("F1")]
    #[test]
    fn panic_の無いレスポンスにも_メッセージの無いレスポンスにも_none_を返す() {
        let resp = json!({"messages": [{"severity": "info", "data": "2"}]});
        assert_eq!(pure::panic_line(&resp), None);
        assert_eq!(pure::panic_line(&json!({})), None);
    }
}

mod 起動前の準備 {
    //! ja: 起動前の準備
    //!
    //! import を追加したり取り除いたりする処理。
    use super::*;

    /// ja: init ファイルの中身から import の行を取り除いて返す
    #[story("G2")]
    #[test]
    fn init_ファイルの中身から_import_の行を取り除いて返す() {
        // init は既存の環境の上に追加するので、import を書けない。
        assert_eq!(pure::strip_imports("import Foo\ndef x := 1"), "def x := 1");
    }

    /// ja: import の行があるファイルだけを import を含むと判定し、コメントの中の import は見ない
    #[story("G2")]
    #[test]
    fn import_の行があるファイルだけを_import_を含むと判定し_コメントの中の_import_は見ない() {
        assert!(pure::has_import("\nimport Mathlib\ndef f := 1"));
        assert!(!pure::has_import("def f := 1  -- import ではない"));
    }

    /// ja: lake env のキャッシュの行から、変数の名前と値の組を返す
    #[story("G1")]
    #[test]
    fn lake_env_のキャッシュの行から_変数の名前と値の組を返す() {
        let env = pure::parse_env_lines("LEAN_PATH=/a:/b\nLD_LIBRARY_PATH=\n");
        let want = [("LEAN_PATH", "/a:/b"), ("LD_LIBRARY_PATH", "")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        assert_eq!(env, want);
    }

    /// ja: キャッシュより新しい lean-toolchain があれば、キャッシュが古いと判定する
    #[story("G4", "G6")]
    #[test]
    fn キャッシュより新しい_lean_toolchain_があれば_キャッシュが古いと判定する() {
        // LEAN_PATH は core の .olean も指す。前のバージョンのキャッシュを再利用すると、
        // repl は起動するのに import がすべて失敗して、原因が分からなくなる。
        let dir = tmp();
        let project = dir.path().join("proj");
        fs::create_dir(&project).expect("mkdir");
        let manifest = project.join("lake-manifest.json");
        fs::write(&manifest, "{}").expect("write");
        let cache = dir.path().join("cache");
        fs::write(&cache, "LEAN_PATH=old\n").expect("write");

        touch(&manifest, 1);
        touch(&cache, 2);
        assert!(!boot::lake_env_stale(
            &path_str(&cache),
            &path_str(&project)
        ));

        let tc = project.join("lean-toolchain");
        fs::write(&tc, "leanprover/lean4:v4.33.1\n").expect("write");
        touch(&tc, 3);
        assert!(boot::lake_env_stale(&path_str(&cache), &path_str(&project)));
    }

    /// ja: キャッシュより新しい lakefile.toml か lakefile.lean があれば、キャッシュが古いと判定する
    #[story("G4", "G6")]
    #[test]
    fn キャッシュより新しい_lakefile_toml_か_lakefile_lean_があれば_キャッシュが古いと判定する() {
        // lakefile に require を足して lake update をしていないとき、lake env を実行すれば
        // manifest に無いという理由を表示できる。キャッシュを使うと import の失敗だけになる。
        for name in ["lakefile.toml", "lakefile.lean"] {
            let dir = tmp();
            let project = dir.path().join("proj");
            fs::create_dir(&project).expect("mkdir");
            let lakefile = project.join(name);
            fs::write(&lakefile, "").expect("write");
            let cache = dir.path().join("cache");
            fs::write(&cache, "LEAN_PATH=old\n").expect("write");

            touch(&lakefile, 1);
            touch(&cache, 2);
            assert!(!boot::lake_env_stale(
                &path_str(&cache),
                &path_str(&project)
            ));
            touch(&lakefile, 3);
            assert!(
                boot::lake_env_stale(&path_str(&cache), &path_str(&project)),
                "{name}"
            );
        }
    }
}

mod エンジンのバージョン {
    //! ja: エンジンのバージョン
    //!
    //! 使う Lean のバージョンから repl のタグとパスを決める。
    use super::*;

    const TAGS: [&str; 3] = ["v4.32.0", "v4.33.0", "v4.34.0-rc2"];

    /// ja: toolchain の名前からバージョンの部分だけを返す
    #[story("G3")]
    #[test]
    fn toolchain_の名前からバージョンの部分だけを返す() {
        assert_eq!(
            pure::toolchain_version("leanprover/lean4:v4.34.0-rc2"),
            "v4.34.0-rc2"
        );
        assert_eq!(pure::toolchain_version("v4.33.0"), "v4.33.0");
    }

    /// ja: 自分でビルドしたエンジンの toolchain が違えば、両方のバージョンとビルドし直すコマンドを含む警告を返す
    #[story("G4")]
    #[test]
    fn 自分でビルドしたエンジンの_toolchain_が違えば_両方のバージョンとビルドし直すコマンドを含む警告を返す()
     {
        let got = pure::toolchain_warning(true, "v4.33.0", "v4.34.0", "/eng").expect("警告しない");
        assert!(
            got.contains("使うバージョン=v4.34.0 / エンジン=v4.33.0"),
            "{got}"
        );
        assert!(got.contains("cd /eng && lake build repl"), "{got}");
    }

    /// ja: toolchain が同じか、leani が用意したエンジンか、toolchain を読めなければ None を返す
    #[story("G4")]
    #[test]
    fn toolchain_が同じか_leani_が用意したエンジンか_toolchain_を読めなければ_none_を返す() {
        assert_eq!(
            pure::toolchain_warning(true, "v4.34.0", "v4.34.0", "/e"),
            None
        );
        assert_eq!(
            pure::toolchain_warning(false, "v4.33.0", "v4.34.0", "/e"),
            None
        );
        // lean-toolchain が読めなかったときは比べない。
        assert_eq!(pure::toolchain_warning(true, "", "v4.34.0", "/e"), None);
    }

    /// ja: 既定の配布元を省いた toolchain を、省かない toolchain とバージョンだけで比べる
    #[story("G3", "G4")]
    #[test]
    fn 既定の配布元を省いた_toolchain_を_省かない_toolchain_とバージョンだけで比べる() {
        // elan は `v4.34.0` を `leanprover/lean4:v4.34.0` と同じ toolchain として扱う。
        let short = "v4.34.0";
        let full = "leanprover/lean4:v4.34.0";
        assert_eq!(pure::toolchain_warning(true, short, full, "/e"), None);
        assert_eq!(pure::toolchain_warning(true, full, short, "/e"), None);
        assert!(pure::toolchain_warning(true, "v4.33.0", full, "/e").is_some());
    }

    /// ja: rc を、同じバージョンの正式リリースより前で、古いバージョンより後に並べる
    #[story("G3")]
    #[test]
    fn rc_を_同じバージョンの正式リリースより前で_古いバージョンより後に並べる() {
        assert!(pure::version_key("v4.33.0-rc1") < pure::version_key("v4.33.0"));
        assert!(pure::version_key("v4.33.0") < pure::version_key("v4.34.0-rc1"));
    }

    /// ja: 解釈できないバージョンには None を返す
    #[story("G3")]
    #[test]
    fn 解釈できないバージョンには_none_を返す() {
        for tag in ["v4.33", "nightly-2026-01-01", "4.33.0"] {
            assert_eq!(pure::version_key(tag), None, "解釈できてしまう: {tag:?}");
        }
    }

    /// ja: 同じ名前のタグがあれば、そのタグを返す
    #[story("G3")]
    #[test]
    fn 同じ名前のタグがあれば_そのタグを返す() {
        assert_eq!(pure::pick_tag("v4.33.0", &TAGS).as_deref(), Some("v4.33.0"));
    }

    /// ja: タグの無い patch リリースには、その前のタグを返す
    #[story("G3")]
    #[test]
    fn タグの無い_patch_リリースには_その前のタグを返す() {
        // repl は v4.33.1 にタグを付けない。API は patch で変わらない。
        assert_eq!(pure::pick_tag("v4.33.1", &TAGS).as_deref(), Some("v4.33.0"));
    }

    /// ja: どのタグより古いバージョンか、解釈できないバージョンには、タグを返さない
    #[story("G3")]
    #[test]
    fn どのタグより古いバージョンか_解釈できないバージョンには_タグを返さない() {
        assert_eq!(pure::pick_tag("v4.0.0", &["v4.32.0", "v4.33.0"]), None);
        assert_eq!(pure::pick_tag("nightly", &["v4.33.0"]), None);
    }

    /// ja: パスの指定が無ければ、キャッシュの下のバージョンの名前のパスを返す
    #[story("G3")]
    #[test]
    fn パスの指定が無ければ_キャッシュの下のバージョンの名前のパスを返す() {
        let got = pure::engine_dir(None, "leanprover/lean4:v4.33.0", "/cache");
        assert_eq!(got.as_deref(), Ok("/cache/v4.33.0"));
    }

    /// ja: 指定されたパスはそのまま返す
    #[story("G3")]
    #[test]
    fn 指定されたパスはそのまま返す() {
        let got = pure::engine_dir(Some("/opt/repl"), "leanprover/lean4:v4.33.0", "/cache");
        assert_eq!(got.as_deref(), Ok("/opt/repl"));
    }

    /// ja: .. や . のように、キャッシュの下の 1 つの場所を指さないバージョン名にはエラーを返す
    #[story("G3")]
    #[test]
    fn や_のように_キャッシュの下の_1_つの場所を指さないバージョン名にはエラーを返す() {
        // build_engine はこの場所を消してから作り直す。`..` を含む名前を
        // 受け付けると、関係ないディレクトリを消してしまう。
        for tc in ["leanprover/lean4:..", "..", "."] {
            assert!(pure::engine_dir(None, tc, "/cache").is_err(), "{tc:?}");
        }
    }
}

// ----------------------------------------------- 設定のテストのデータ

/// HOME が /home で、vars の環境変数だけがある Ctx。
fn ctx_with(vars: &[(&str, &str)], cwd: &str) -> Ctx {
    let var = |k: &str| match (k, vars.iter().find(|(name, _)| *name == k)) {
        (_, Some((_, v))) => Some(v.to_string()),
        ("HOME", None) => Some("/home".to_string()),
        _ => None,
    };
    Ctx::new(var, cwd, false)
}

fn ctx_at(cwd: &str) -> Ctx {
    ctx_with(&[], cwd)
}

fn table(src: &str) -> toml::Table {
    src.parse().expect("TOML として読めない")
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn toolchain_dir(dir: &Path, name: &str, tc: &str) -> String {
    let d = dir.join(name);
    fs::create_dir(&d).expect("mkdir");
    fs::write(d.join("lean-toolchain"), format!("{tc}\n")).expect("write");
    path_str(&d)
}

fn built_engine(dir: &Path, tc: &str) -> String {
    let eng = toolchain_dir(dir, "eng", tc);
    fs::create_dir_all(format!("{eng}/.lake/build/bin")).expect("mkdir");
    fs::write(format!("{eng}/.lake/build/bin/repl"), "").expect("write");
    eng
}

/// names の実行ファイルだけを置いたディレクトリを、PATH として返す。
/// テストは実行ファイルを実行しないので、中身は空のスクリプトにする。
fn tools_path(dir: &Path, names: &[&str]) -> String {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    for name in names {
        let tool = bin.join(name);
        fs::write(&tool, "#!/bin/sh\n").expect("write");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path_str(&bin)
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

/// テストの一時的なリポジトリで git を動かす。commit に署名せず、hook を動かさない。
fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=leani",
            "-c",
            "user.email=leani@example.com",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .status()
        .expect("git")
        .success();
    assert!(ok, "git {args:?}");
}

/// files を書いて、message で commit する。
fn commit(dir: &Path, files: &[(&str, &str)], message: &str) {
    files.iter().for_each(|(name, text)| {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    });
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

/// ファイルの更新時刻を、1970 年から secs 秒の時刻にする。
fn touch(path: &Path, secs: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs)))
        .expect("set_modified");
}

/// 名前と中身を決めたシェルスクリプトを dir/bin に置き、PATH として返す。
///
/// boot は子プロセスに Ctx の PATH しか渡さないので、スクリプトが mkdir や sleep を
/// 使えるように、スクリプトの先頭で PATH を標準のものにする。
fn fake_tools(dir: &Path, tools: &[(&str, &str)]) -> String {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    for (name, body) in tools {
        let tool = bin.join(name);
        fs::write(&tool, format!("#!/bin/sh\nPATH=/bin:/usr/bin\n{body}\n")).expect("write");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path_str(&bin)
}

/// 表示を受け取るだけの出口。boot の表示はテストでは確かめない。
fn sink() -> Vec<u8> {
    Vec::new()
}

/// 用意の失敗 (`Setup`) の理由。ほかの結果ならテストを失敗にする。
fn setup_why<T: std::fmt::Debug>(got: Result<T, EngineFault>) -> String {
    match got {
        Err(EngineFault::Setup(why)) => why,
        other => panic!("Setup にならない: {other:?}"),
    }
}

/// `mark` のファイルができたら、Ctrl-C が押されたことにする。偽のコマンドが
/// 動き始めてから止めるため。
fn interrupt_when(ctx: &Ctx, mark: &Path) -> thread::JoinHandle<()> {
    let flag = ctx.interrupted.clone();
    let mark = mark.to_path_buf();
    thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(30);
        while !mark.exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        flag.store(true, SeqCst);
    })
}

/// 印のファイルを作ってから終わらずに待つ、偽のコマンドの中身。
fn hang_after(mark: &Path) -> String {
    format!(": > {}; sleep 30", path_str(mark))
}

mod 環境変数から作る_ctx {
    //! ja: 環境変数から作る Ctx
    use super::*;

    fn ctx_tty(vars: &[(&str, &str)]) -> Ctx {
        let var = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        };
        Ctx::new(var, "/", true)
    }

    /// ja: 端末で NO_COLOR が空でなければ色を付けず、FORCE_COLOR もあれば色を付ける
    #[story("G7")]
    #[test]
    fn 端末で_no_color_が空でなければ色を付けず_force_color_もあれば色を付ける() {
        assert!(ctx_tty(&[]).color);
        assert!(ctx_tty(&[("NO_COLOR", "")]).color);
        assert!(!ctx_tty(&[("NO_COLOR", "1")]).color);
        assert!(ctx_tty(&[("NO_COLOR", "1"), ("FORCE_COLOR", "1")]).color);
    }

    /// ja: 空の XDG_CONFIG_HOME と XDG_STATE_HOME には、HOME の下の既定の場所を使う
    #[story("G7")]
    #[test]
    fn 空の_xdg_config_home_と_xdg_state_home_には_home_の下の既定の場所を使う() {
        let ctx = ctx_with(&[("XDG_CONFIG_HOME", ""), ("XDG_STATE_HOME", "")], "/");
        assert_eq!(ctx.config, "/home/.config/leani/config.toml");
        assert_eq!(ctx.state, "/home/.local/state/leani");
    }

    /// ja: 空の MANPAGER は飛ばして PAGER を使い、PAGER も空なら less を使う
    #[story("C7")]
    #[test]
    fn 空の_manpager_は飛ばして_pager_を使い_pager_も空なら_less_を使う() {
        let ctx = ctx_with(&[("MANPAGER", ""), ("PAGER", "more")], "/");
        assert_eq!(ctx.pager, "more");
        let ctx = ctx_with(&[("MANPAGER", ""), ("PAGER", "")], "/");
        assert_eq!(ctx.pager, "less");
    }
}

mod 設定の値の型 {
    //! ja: 設定の値の型
    //!
    //! TOML には何でも書ける。型が違う値は panic ではなく ConfigError にする。
    use super::*;

    fn resolve_err(src: &str) -> String {
        config::resolve(&ctx_at("/"), None, None, &[], &table(src))
            .expect_err("エラーにならない")
            .0
    }

    /// ja: imports を文字列で書くと、配列を求めるエラーを返す
    #[story("G4")]
    #[test]
    fn imports_を文字列で書くと_配列を求めるエラーを返す() {
        // エラーにせず受け付けると 1 文字ずつの import になり、どれも解決できないので
        // ヘッダがすべて捨てられる (import Lean も消える)。
        let why = resolve_err("default = \"m\"\n[env.m]\nimports = \"Mathlib\"\n");
        assert!(why.contains("配列"), "{why}");
    }

    /// ja: 文字列で書くべき値が別の型なら、そのキーの名前を含むエラーを返す
    #[story("G4")]
    #[test]
    fn 文字列で書くべき値が別の型なら_そのキーの名前を含むエラーを返す() {
        for (key, value) in [("project", "3"), ("engine", "true"), ("prompt", "5")] {
            let why = resolve_err(&format!("default = \"m\"\n[env.m]\n{key} = {value}\n"));
            assert!(why.contains(key), "{why}");
        }
    }

    /// ja: 表で書くべき env や env.m が別の型なら、表を求めるエラーを返す
    #[story("G4")]
    #[test]
    fn 表で書くべき_env_や_env_m_が別の型なら_表を求めるエラーを返す() {
        let why = resolve_err("default = \"m\"\nenv = 3\n");
        assert!(why.contains("env は表"), "{why}");
        let why = resolve_err("default = \"m\"\n[env]\nm = \"nope\"\n");
        assert!(why.contains("env.m は表"), "{why}");
    }

    /// ja: default が文字列でなければ、default を含むエラーを返す
    #[story("G4")]
    #[test]
    fn default_が文字列でなければ_default_を含むエラーを返す() {
        let why = resolve_err("default = 3\n[env.m]\n");
        assert!(why.contains("default"), "{why}");
    }

    /// ja: 正しく書いた設定からは、名前と imports と prompt をそのまま返す
    #[story("G4", "G5")]
    #[test]
    fn 正しく書いた設定からは_名前と_imports_と_prompt_をそのまま返す() {
        let cfg = table("default = \"m\"\n[env.m]\nimports = [\"A\", \"B\"]\nprompt = \"> \"\n");
        let got = config::resolve(&ctx_at("/"), None, None, &[], &cfg).expect("resolve");
        assert_eq!(
            (got.name.as_str(), got.imports, got.prompt.as_str()),
            ("m", vec!["A".to_string(), "B".to_string()], "> ")
        );
    }
}

mod 設定に書けないキー {
    //! ja: 設定に書けないキー
    //!
    //! 書き間違えたキーを無視すると、書いたつもりの設定が効かないまま起動する。
    use super::*;

    fn resolve_err(src: &str) -> String {
        config::resolve(&ctx_at("/"), None, None, &[], &table(src))
            .expect_err("エラーにならない")
            .0
    }

    /// ja: 環境の表に imports でなく import と書くと、そのキーの名前と書けるキーを含むエラーを返す
    #[story("G4")]
    #[test]
    fn 環境の表に_imports_でなく_import_と書くと_そのキーの名前と書けるキーを含むエラーを返す() {
        let why = resolve_err("default = \"m\"\n[env.m]\nimport = [\"Mathlib\"]\n");
        assert!(why.contains("env.m.import"), "{why}");
        assert!(why.contains("imports"), "{why}");
    }

    /// ja: 一番上に default でなく defualt と書くと、そのキーの名前を含むエラーを返す
    #[story("G4")]
    #[test]
    fn 一番上に_default_でなく_defualt_と書くと_そのキーの名前を含むエラーを返す() {
        let why = resolve_err("defualt = \"m\"\n[env.m]\n");
        assert!(why.contains("defualt"), "{why}");
    }

    /// ja: env でなく envs の表に環境を書くと、envs を含むエラーを返す
    #[story("G4")]
    #[test]
    fn env_でなく_envs_の表に環境を書くと_envs_を含むエラーを返す() {
        let why = resolve_err("default = \"m\"\n[envs.m]\nimports = [\"A\"]\n");
        assert!(why.contains("envs"), "{why}");
    }
}

mod 起動する環境の決め方 {
    //! ja: 起動する環境の決め方
    //!
    //! docs/guide/config.md の「起動する環境の決まり方」と、エンジンの優先順位。
    use super::*;

    const CFG: &str = r#"
default = "d"
engine = "/top/engine"

[env.d]
imports = ["D"]

[env.m]
project = "/m"
imports = ["M"]
engine = "/m/engine"
"#;

    fn resolve(
        ctx: &Ctx,
        name: Option<&str>,
        project: Option<&str>,
        imports: &[&str],
    ) -> EnvConfig {
        let imports = imports.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        config::resolve(ctx, name, project, &imports, &table(CFG)).expect("resolve")
    }

    /// ja: 設定ファイルに相対パスで書いた project と engine は、設定ファイルのあるディレクトリから解決する
    #[story("G5")]
    #[test]
    fn 設定ファイルに相対パスで書いた_project_と_engine_は_設定ファイルのあるディレクトリから解決する()
     {
        let ctx = ctx_with(&[("LEANI_CONFIG", "/conf/leani/config.toml")], "/work");
        let cfg =
            table("engine = \"eng\"\n[env.m]\nproject = \"proj\"\n[env.n]\nengine = \"../own\"\n");
        let m = config::resolve(&ctx, Some("m"), None, &[], &cfg).expect("resolve");
        assert_eq!(
            (m.project.as_deref(), m.engine.as_deref()),
            (Some("/conf/leani/proj"), Some("/conf/leani/eng"))
        );
        let n = config::resolve(&ctx, Some("n"), None, &[], &cfg).expect("resolve");
        assert_eq!(n.engine.as_deref(), Some("/conf/own"));
    }

    /// ja: -p に相対パスを指定したら、カレントディレクトリから解決する
    #[story("G5")]
    #[test]
    fn p_に相対パスを指定したら_カレントディレクトリから解決する() {
        let ctx = ctx_with(&[("LEANI_CONFIG", "/conf/leani/config.toml")], "/work");
        let got =
            config::resolve(&ctx, Some("m"), Some("proj"), &[], &table(CFG)).expect("resolve");
        assert_eq!(got.project.as_deref(), Some("/work/proj"));
    }

    /// ja: 空の project を指定したら、default を使わずにプロジェクトの無い環境を選ぶ
    #[story("G5")]
    #[test]
    fn 空の_project_を指定したら_default_を使わずにプロジェクトの無い環境を選ぶ() {
        let got = resolve(&ctx_at("/"), None, Some(""), &[]);
        assert_eq!((got.name.as_str(), got.project), ("plain", None));
    }

    /// ja: 名前と空の project を指定したら、設定の project を使わずにプロジェクトの無い環境を返す
    #[story("G5")]
    #[test]
    fn 名前と空の_project_を指定したら_設定の_project_を使わずにプロジェクトの無い環境を返す() {
        let got = resolve(&ctx_at("/"), Some("m"), Some(""), &[]);
        assert_eq!((got.name.as_str(), got.project), ("m", None));
    }

    /// ja: 環境の名前を指定したら、default ではなくその環境を選ぶ
    #[story("G5")]
    #[test]
    fn 環境の名前を指定したら_default_ではなくその環境を選ぶ() {
        assert_eq!(resolve(&ctx_at("/"), Some("m"), None, &[]).name, "m");
    }

    /// ja: 名前と project と import を指定したら、環境の project と imports を置き換える
    #[story("G5")]
    #[test]
    fn 名前と_project_と_import_を指定したら_環境の_project_と_imports_を置き換える() {
        let got = resolve(&ctx_at("/"), Some("m"), Some("/p"), &["X"]);
        assert_eq!(
            (got.name.as_str(), got.imports, got.project.as_deref()),
            ("m", vec!["X".to_string()], Some("/p"))
        );
    }

    /// ja: import だけを指定したら、default でなく、その import の plain の環境を選ぶ
    #[story("G5", "G6")]
    #[test]
    fn import_だけを指定したら_default_でなく_その_import_の_plain_の環境を選ぶ() {
        let dir = tmp();
        let got = resolve(&ctx_at(&path_str(dir.path())), None, None, &["X"]);
        assert_eq!(
            (got.name.as_str(), got.imports),
            ("plain", vec!["X".to_string()])
        );
    }

    /// ja: 環境に engine があればそれを使い、無ければ最上位の engine を使う
    #[story("G3", "G5")]
    #[test]
    fn 環境に_engine_があればそれを使い_無ければ最上位の_engine_を使う() {
        let ctx = ctx_at("/");
        let engine = |name| resolve(&ctx, name, None, &[]).engine;
        assert_eq!(engine(Some("m")).as_deref(), Some("/m/engine"));
        assert_eq!(engine(None).as_deref(), Some("/top/engine"));
    }

    /// ja: 設定に engine が無ければ LEANI_ENGINE の値を使う
    #[story("G3")]
    #[test]
    fn 設定に_engine_が無ければ_leani_engine_の値を使う() {
        let ctx = ctx_with(&[("LEANI_ENGINE", "/env/engine")], "/");
        let cfg = table("default = \"d\"\n[env.d]\n");
        let got = config::resolve(&ctx, None, None, &[], &cfg).expect("resolve");
        assert_eq!(got.engine.as_deref(), Some("/env/engine"));
    }

    /// ja: 名前を付けずに import だけを指定したら、最上位の engine を使う
    #[story("G3", "G5")]
    #[test]
    fn 名前を付けずに_import_だけを指定したら_最上位の_engine_を使う() {
        let dir = tmp();
        let got = resolve(&ctx_at(&path_str(dir.path())), None, None, &["X"]);
        assert_eq!(got.engine.as_deref(), Some("/top/engine"));
    }
}

mod env_で起動の結果を受けたあとにすることの決め方 {
    //! ja: :env で起動の結果を受けたあとにすることの決め方
    //!
    //! `switch::on_boot` の返り値を確かめる。環境は名前で表す。切り替え先は wide、元の環境は core にする。起動したエンジンと、
    //! 起動に失敗したエンジンは `()` で表す。
    use super::*;

    type Step = Next<&'static str, (), ()>;

    fn target() -> Switch<&'static str> {
        Switch::Target {
            to: "wide",
            back: "core",
        }
    }

    fn back() -> Switch<&'static str> {
        Switch::Back { back: "core" }
    }

    /// `on_boot` の返り値に従って、`results` の順に起動の結果を渡していく。`GoBack` なら
    /// 次の結果を渡し、ほかの返り値で止める。起動した環境の順と、最後の返り値を返す。
    /// 結果が足りなくなったら失敗する。`Repl::cmd_env` のループを書き写したもので、
    /// `cmd_env` そのものは確かめない。
    fn run(results: Vec<Booted<(), ()>>) -> (Vec<&'static str>, Step) {
        let mut now = target();
        let mut started = Vec::new();
        for got in results {
            started.push(*now.booting());
            match switch::on_boot(now, got) {
                Next::GoBack { next, .. } => now = next,
                end => return (started, end),
            }
        }
        panic!("起動の結果が足りない: {started:?}")
    }

    /// ja: 切り替え先の起動に成功した結果には Install を返す
    #[story("G5")]
    #[test]
    fn 切り替え先の起動に成功した結果には_install_を返す() {
        assert_eq!(switch::on_boot(target(), Booted::Ok(())), Step::Install(()));
    }

    /// ja: 切り替え先の起動に失敗した結果と中断した結果には、元の環境を起動する GoBack を返す
    #[story("G4", "G5")]
    #[test]
    fn 切り替え先の起動に失敗した結果と中断した結果には_元の環境を起動する_goback_を返す() {
        for got in [Booted::Failed(()), Booted::Interrupted(())] {
            let next = switch::on_boot(target(), got);
            assert_eq!(
                next,
                Step::GoBack {
                    failed: (),
                    next: back()
                }
            );
        }
    }

    /// ja: 元の環境の起動に成功した結果には Install を返す
    #[story("G4", "G5")]
    #[test]
    fn 元の環境の起動に成功した結果には_install_を返す() {
        assert_eq!(switch::on_boot(back(), Booted::Ok(())), Step::Install(()));
    }

    /// ja: 元の環境の起動を中断した結果には Suspend を返す
    #[story("G4", "G5")]
    #[test]
    fn 元の環境の起動を中断した結果には_suspend_を返す() {
        assert_eq!(
            switch::on_boot(back(), Booted::Interrupted(())),
            Step::Suspend(())
        );
    }

    /// ja: 元の環境の起動に失敗した結果には Lose を返す
    #[story("G4", "G5")]
    #[test]
    fn 元の環境の起動に失敗した結果には_lose_を返す() {
        assert_eq!(switch::on_boot(back(), Booted::Failed(())), Step::Lose(()));
    }

    /// ja: どの起動の結果の組み合わせでも、返り値に従うと切り替え先、元の環境の順に 2 回までしか起動せず、どちらかの起動に成功したときだけ Install を返す
    #[story("G4", "G5")]
    #[test]
    fn どの起動の結果の組み合わせでも_返り値に従うと切り替え先_元の環境の順に_2_回までしか起動せず_どちらかの起動に成功したときだけ_install_を返す()
     {
        let all = || [Booted::Ok(()), Booted::Interrupted(()), Booted::Failed(())];
        for first in all() {
            for second in all() {
                let ok = first == Booted::Ok(()) || second == Booted::Ok(());
                let want: &[&str] = match first {
                    Booted::Ok(()) => &["wide"],
                    _ => &["wide", "core"],
                };
                let (started, end) = run(vec![first.clone(), second.clone()]);
                assert_eq!(started, want, "{first:?} {second:?}");
                assert_eq!(
                    end == Step::Install(()),
                    ok,
                    "{first:?} {second:?}: {end:?}"
                );
            }
        }
    }
}

mod 起動を中止する理由 {
    //! ja: 起動を中止する理由
    use super::*;

    /// elan、lake、git がそろった PATH の Ctx。
    fn ctx(dir: &Path) -> Ctx {
        ctx_with(&[("PATH", &tools_path(dir, &["elan", "lake", "git"]))], "/")
    }

    /// lean-toolchain と lakefile.toml を置いた Lake プロジェクト。
    fn project(dir: &Path, tc: &str) -> String {
        let proj = toolchain_dir(dir, "proj", tc);
        std::fs::write(format!("{proj}/lakefile.toml"), "name = \"proj\"\n").expect("write");
        proj
    }

    fn make(ctx: &Ctx, project: Option<&str>, engine: Option<&str>) -> EnvConfig {
        EnvConfig::make(ctx, "t", project, &[], None, engine)
    }

    /// ja: エンジンとプロジェクトのバージョンが違えば、そのことと lake build repl の手順を理由として返す
    #[story("G3", "G4")]
    #[test]
    fn エンジンとプロジェクトのバージョンが違えば_そのことと_lake_build_repl_の手順を理由として返す()
     {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
        let proj = project(dir.path(), "leanprover/lean4:v4.34.0");
        let ctx = ctx(dir.path());
        let why = config::problem(&ctx, &make(&ctx, Some(&proj), Some(&eng))).unwrap_or_default();
        assert!(why.contains("バージョンがプロジェクトと違う"), "{why}");
        assert!(why.contains("lake build repl"), "{why}");
    }

    /// ja: エンジンとプロジェクトの toolchain が書き方だけ違うなら、理由を返さない
    #[story("G4")]
    #[test]
    fn エンジンとプロジェクトの_toolchain_が書き方だけ違うなら_理由を返さない() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.34.0");
        let proj = project(dir.path(), "v4.34.0");
        let ctx = ctx(dir.path());
        let got = config::problem(&ctx, &make(&ctx, Some(&proj), Some(&eng)));
        assert_eq!(got, None);
    }

    /// ja: プロジェクトかエンジンの toolchain が stable のようなチャンネルなら、理由を返さない
    #[story("G4")]
    #[test]
    fn プロジェクトかエンジンの_toolchain_が_stable_のようなチャンネルなら_理由を返さない() {
        // チャンネルが指すバージョンは elan に聞かないと分からない。文字列で比べると、
        // 同じバージョンでも違うと判定して起動を中止する。
        for (proj_tc, eng_tc) in [
            ("leanprover/lean4:stable", "leanprover/lean4:v4.33.0"),
            ("leanprover/lean4:v4.33.0", "stable"),
        ] {
            let dir = tmp();
            let eng = built_engine(dir.path(), eng_tc);
            let proj = project(dir.path(), proj_tc);
            let ctx = ctx(dir.path());
            let got = config::problem(&ctx, &make(&ctx, Some(&proj), Some(&eng)));
            assert_eq!(got, None, "{proj_tc} {eng_tc}");
        }
    }

    /// ja: プロジェクトの場所が無ければ、Lake プロジェクトが無いという理由を返す
    #[story("G4")]
    #[test]
    fn プロジェクトの場所が無ければ_lake_プロジェクトが無いという理由を返す() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
        let no = path_str(&dir.path().join("no"));
        let ctx = ctx(dir.path());
        let why = config::problem(&ctx, &make(&ctx, Some(&no), Some(&eng))).unwrap_or_default();
        assert!(why.contains("Lake プロジェクトが無い"), "{why}");
    }

    /// ja: プロジェクトのディレクトリに lakefile が無ければ、lakefile が無いという理由を返す
    #[story("G4")]
    #[test]
    fn プロジェクトのディレクトリに_lakefile_が無ければ_lakefile_が無いという理由を返す() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
        let src = path_str(&dir.path().join("src"));
        std::fs::create_dir(&src).expect("mkdir");
        let ctx = ctx(dir.path());
        let why = config::problem(&ctx, &make(&ctx, Some(&src), Some(&eng))).unwrap_or_default();
        assert!(why.contains("lakefile が無い"), "{why}");
    }

    /// ja: Lake プロジェクトの中のディレクトリをプロジェクトにすると、lakefile が無いことと、lakefile のある親ディレクトリを理由として返す
    #[story("G4")]
    #[test]
    fn lake_プロジェクトの中のディレクトリをプロジェクトにすると_lakefile_が無いことと_lakefile_のある親ディレクトリを理由として返す()
     {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
        let proj = project(dir.path(), "leanprover/lean4:v4.33.0");
        let sub = format!("{proj}/sub");
        std::fs::create_dir(&sub).expect("mkdir");
        let ctx = ctx(dir.path());
        let why = config::problem(&ctx, &make(&ctx, Some(&sub), Some(&eng))).unwrap_or_default();
        assert!(why.contains("lakefile が無い"), "{why}");
        assert!(why.contains(&format!("親ディレクトリ: {proj}")), "{why}");
    }

    /// ja: 指定したエンジンが無いか未ビルドなら、無いか未ビルドだという理由を返す
    #[story("G3", "G4")]
    #[test]
    fn 指定したエンジンが無いか未ビルドなら_無いか未ビルドだという理由を返す() {
        let dir = tmp();
        let ctx = ctx(dir.path());
        let no = path_str(&dir.path().join("no"));
        let why = config::problem(&ctx, &make(&ctx, None, Some(&no))).unwrap_or_default();
        assert!(why.contains("エンジンが無い"), "{why}");
        let eng = toolchain_dir(dir.path(), "eng", "leanprover/lean4:v4.33.0");
        let why = config::problem(&ctx, &make(&ctx, None, Some(&eng))).unwrap_or_default();
        assert!(why.contains("未ビルド"), "{why}");
    }

    /// ja: elan、lake、git のどれかが PATH に無ければ、無いコマンドの名前を含む理由を返す
    #[story("G4")]
    #[test]
    fn elan_lake_git_のどれかが_path_に無ければ_無いコマンドの名前を含む理由を返す() {
        // git はエンジンを leani が用意するときだけ必要になる。
        for tool in ["elan", "lake", "git"] {
            let dir = tmp();
            let others = ["elan", "lake", "git"]
                .into_iter()
                .filter(|t| *t != tool)
                .collect::<Vec<_>>();
            let ctx = ctx_with(&[("PATH", &tools_path(dir.path(), &others))], "/");
            let why = config::problem(&ctx, &make(&ctx, None, None)).unwrap_or_default();
            assert!(why.contains(&format!("{tool} が PATH に無い")), "{why}");
        }
    }

    /// ja: ルートが REPL のモジュールを import する環境には、エンジンのモジュールと名前が同じだという理由を返す
    #[story("G4")]
    #[test]
    fn ルートが_repl_のモジュールを_import_する環境には_エンジンのモジュールと名前が同じだという理由を返す()
     {
        // Lean は REPL/ を持つ最初の検索パス (エンジンの lib) だけを探すので、
        // プロジェクトの REPL.Mine を見つけられずに起動に失敗する。
        for name in ["REPL", "REPL.Mine"] {
            let dir = tmp();
            let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
            let ctx = ctx(dir.path());
            let cfg = EnvConfig::make(&ctx, "t", None, &[name.to_string()], None, Some(&eng));
            let why = config::problem(&ctx, &cfg).unwrap_or_default();
            assert!(
                why.contains("エンジンのモジュールと名前が同じ"),
                "{name}: {why}"
            );
            assert!(why.contains(name), "{name}: {why}");
        }
    }

    /// ja: 名前に REPL を含んでいても、ルートが REPL でないモジュールには理由を返さない
    #[story("G4")]
    #[test]
    fn 名前に_repl_を含んでいても_ルートが_repl_でないモジュールには理由を返さない() {
        for name in ["REPLTools", "Foo.REPL"] {
            let dir = tmp();
            let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
            let ctx = ctx(dir.path());
            let cfg = EnvConfig::make(&ctx, "t", None, &[name.to_string()], None, Some(&eng));
            assert_eq!(config::problem(&ctx, &cfg), None, "{name}");
        }
    }

    /// ja: エンジン、プロジェクト、コマンドがそろっていれば、理由を返さない
    #[story("G4")]
    #[test]
    fn エンジン_プロジェクト_コマンドがそろっていれば_理由を返さない() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v4.33.0");
        let proj = project(dir.path(), "leanprover/lean4:v4.33.0");
        let ctx = ctx(dir.path());
        assert_eq!(
            config::problem(&ctx, &make(&ctx, Some(&proj), Some(&eng))),
            None
        );
    }
}

mod 設定ファイルの読み込み {
    //! ja: 設定ファイルの読み込み
    use super::*;

    /// ja: TOML として読めない設定ファイルには、読めないという ConfigError を返す
    #[story("G4")]
    #[test]
    fn toml_として読めない設定ファイルには_読めないという_configerror_を返す() {
        let dir = tmp();
        let path = dir.path().join("config.toml");
        fs::write(&path, "default = \n").expect("write");
        let why = config::load_config(&path_str(&path)).expect_err("エラーにならない");
        assert!(why.0.contains("設定ファイルを読めない"), "{why}");
    }

    /// ja: 設定ファイルが無ければ空の設定を返す
    #[story("G4", "G6")]
    #[test]
    fn 設定ファイルが無ければ空の設定を返す() {
        let dir = tmp();
        let got = config::load_config(&path_str(&dir.path().join("none.toml")));
        assert_eq!(got, Ok(toml::Table::new()));
    }
}

mod 使うバージョンの決め方 {
    //! ja: 使うバージョンの決め方
    //!
    //! elan run に渡すバージョン。
    //!
    //! エンジンをビルドしたバージョンと合わないと .olean を読み込めない。
    use super::*;

    /// ja: プロジェクトとエンジンの両方に toolchain があれば、プロジェクトの toolchain を返す
    #[story("G3")]
    #[test]
    fn プロジェクトとエンジンの両方に_toolchain_があれば_プロジェクトの_toolchain_を返す() {
        let dir = tmp();
        let ctx = ctx_at("/");
        let proj = toolchain_dir(dir.path(), "proj", "leanprover/lean4:v4.34.0-rc2");
        let eng = toolchain_dir(dir.path(), "eng", "leanprover/lean4:v4.33.0");
        let cfg = EnvConfig::make(&ctx, "t", Some(&proj), &[], None, Some(&eng));
        assert_eq!(
            boot::guess_toolchain(&ctx, &mut io::sink(), &cfg)
                .expect("guess")
                .as_deref(),
            Some("leanprover/lean4:v4.34.0-rc2")
        );
    }

    /// ja: プロジェクトが無く、エンジンを指定していれば、エンジンの toolchain を返す
    #[story("G3")]
    #[test]
    fn プロジェクトが無く_エンジンを指定していれば_エンジンの_toolchain_を返す() {
        // 自分でビルドしたエンジンは leani がビルドし直さないので、そのバージョンに
        // 合わせるしかない。
        // elan のデフォルトのバージョンを使うと、4.34 の .olean を 4.33 で
        // 読み込むことになる。
        let dir = tmp();
        let ctx = ctx_at("/");
        let eng = toolchain_dir(dir.path(), "eng", "leanprover/lean4:v4.33.0");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, Some(&eng));
        assert_eq!(
            boot::guess_toolchain(&ctx, &mut io::sink(), &cfg)
                .expect("guess")
                .as_deref(),
            Some("leanprover/lean4:v4.33.0")
        );
    }

    /// ja: lean のバージョンを調べている途中で Ctrl-C を押すと、中断を返す
    #[story("G3")]
    #[test]
    fn lean_のバージョンを調べている途中で_ctrl_c_を押すと_中断を返す() {
        let dir = tmp();
        let mark = dir.path().join("started");
        let path = fake_tools(dir.path(), &[("lean", &hang_after(&mark))]);
        let ctx = ctx_with(&[("PATH", &path)], "/");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, None);
        let pressed = interrupt_when(&ctx, &mark);
        assert_eq!(
            boot::toolchain(&ctx, &mut io::sink(), &cfg),
            Err(EngineFault::Interrupted)
        );
        pressed.join().expect("join");
    }

    /// ja: プロジェクトもエンジンも無ければ、lean --version が示す elan の既定のバージョンを返す
    #[story("G3")]
    #[test]
    fn プロジェクトもエンジンも無ければ_lean_version_が示す_elan_の既定のバージョンを返す() {
        let dir = tmp();
        let lean = "echo 'Lean (version 4.9.0, x86_64-apple-darwin, commit abc, Release)'";
        let path = fake_tools(dir.path(), &[("lean", lean)]);
        let ctx = ctx_with(&[("PATH", &path)], "/");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, None);
        assert_eq!(
            boot::guess_toolchain(&ctx, &mut io::sink(), &cfg)
                .expect("guess")
                .as_deref(),
            Some("leanprover/lean4:v4.9.0")
        );
    }

    /// `lean --version` が `out` を出す環境で、使うバージョンを決める。
    fn guess_with_lean(lean: &str, project_tc: Option<&str>) -> Option<String> {
        let dir = tmp();
        let path = fake_tools(dir.path(), &[("lean", lean)]);
        let ctx = ctx_with(&[("PATH", &path)], "/");
        let proj = project_tc.map(|tc| toolchain_dir(dir.path(), "proj", tc));
        let cfg = EnvConfig::make(&ctx, "t", proj.as_deref(), &[], None, None);
        boot::guess_toolchain(&ctx, &mut io::sink(), &cfg).expect("guess")
    }

    /// ja: lean --version が nightly のバージョンを示せば、nightly の toolchain を返す
    #[story("G3")]
    #[test]
    fn lean_version_が_nightly_のバージョンを示せば_nightly_の_toolchain_を返す() {
        // v4.24.0 と読むと、別のバージョンのエンジンをビルドして .olean を読めなくなる。
        let lean = "echo 'Lean (version 4.24.0-nightly-2025-10-01, arm64-apple-darwin, commit abc, Release)'";
        assert_eq!(
            guess_with_lean(lean, None).as_deref(),
            Some("leanprover/lean4:nightly-2025-10-01")
        );
    }

    /// ja: lean --version が知らない接尾辞のバージョンを示せば、None を返す
    #[story("G3")]
    #[test]
    fn lean_version_が知らない接尾辞のバージョンを示せば_none_を返す() {
        let lean = "echo 'Lean (version 4.24.0-pre, arm64-apple-darwin, commit abc, Release)'";
        assert_eq!(guess_with_lean(lean, None), None);
    }

    /// ja: lean --version がエンジンを用意するときの時間の上限より長くかかっても、待ってそのバージョンの toolchain を返す
    #[story("G3")]
    #[test]
    fn lean_version_がエンジンを用意するときの時間の上限より長くかかっても_待ってそのバージョンの_toolchain_を返す()
     {
        // elan は lean --version の中で toolchain を取得することがある。途中で止めると、
        // 取得が終わる前に「バージョンが分からない」と表示する。
        let dir = tmp();
        let lean = "sleep 1; echo 'Lean (version 4.9.0, x86_64-apple-darwin, commit abc, Release)'";
        let path = fake_tools(dir.path(), &[("lean", lean)]);
        let mut ctx = ctx_with(&[("PATH", &path)], "/");
        ctx.setup_timeout = Duration::from_millis(100);
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, None);
        assert_eq!(
            boot::guess_toolchain(&ctx, &mut io::sink(), &cfg)
                .expect("guess")
                .as_deref(),
            Some("leanprover/lean4:v4.9.0")
        );
    }

    /// ja: lean のバージョンを調べるあいだ、端末にだけ表示し、終わったら消す
    #[story("G3")]
    #[test]
    fn lean_のバージョンを調べるあいだ_端末にだけ表示し_終わったら消す() {
        // elan が toolchain を取得していると時間がかかる。何も表示しないと、leani が
        // 止まったように見える。終わったら表示を消す。
        let dir = tmp();
        let lean = "echo 'Lean (version 4.9.0, x86_64-apple-darwin, commit abc, Release)'";
        let path = fake_tools(dir.path(), &[("lean", lean)]);
        let mut ctx = ctx_with(&[("PATH", &path)], "/");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, None);
        let shown = |ctx: &Ctx| {
            let mut out = Vec::new();
            boot::guess_toolchain(ctx, &mut out, &cfg).expect("guess");
            String::from_utf8(out).expect("utf-8")
        };
        assert_eq!(shown(&ctx), "");
        ctx.tty = true;
        let got = shown(&ctx);
        assert!(got.contains("Lean のバージョンを調べている"), "{got:?}");
        assert!(got.ends_with("\r\x1b[K"), "{got:?}");
    }

    /// ja: プロジェクトの toolchain が stable なら今のバージョンを返し、取得できなければ stable を返す
    #[story("G3")]
    #[test]
    fn プロジェクトの_toolchain_が_stable_なら今のバージョンを返し_取得できなければ_stable_を返す()
    {
        // チャンネルの名前のままだと、stable が新しいバージョンに進んでも、前の
        // バージョンでビルドしたエンジンを使い続ける。
        let lean = r#"case "$1" in
  +leanprover/lean4:stable) echo 'Lean (version 4.30.0, arm64-apple-darwin, commit abc, Release)' ;;
  *) exit 1 ;;
esac"#;
        assert_eq!(
            guess_with_lean(lean, Some("leanprover/lean4:stable")).as_deref(),
            Some("leanprover/lean4:v4.30.0")
        );
        // 今のバージョンを取得できなければ、チャンネルの名前のまま使う。
        assert_eq!(
            guess_with_lean("exit 1", Some("leanprover/lean4:stable")).as_deref(),
            Some("leanprover/lean4:stable")
        );
    }

    /// ja: 指定したエンジンの toolchain が stable なら、置き換えずに stable を返す
    #[story("G3")]
    #[test]
    fn 指定したエンジンの_toolchain_が_stable_なら_置き換えずに_stable_を返す() {
        // 自分でビルドしたエンジンの lean-toolchain は stable のままなので、置き換えると
        // toolchain が違うという警告を起動のたびに表示する。
        let dir = tmp();
        let lean = "echo 'Lean (version 4.30.0, arm64-apple-darwin, commit abc, Release)'";
        let path = fake_tools(dir.path(), &[("lean", lean)]);
        let ctx = ctx_with(&[("PATH", &path)], "/");
        let eng = toolchain_dir(dir.path(), "eng", "leanprover/lean4:stable");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, Some(&eng));
        assert_eq!(
            boot::guess_toolchain(&ctx, &mut io::sink(), &cfg)
                .expect("guess")
                .as_deref(),
            Some("leanprover/lean4:stable")
        );
    }
}

mod 手動でエンジンを用意する手順 {
    //! ja: 手動でエンジンを用意する手順
    //!
    //! leani が自動で用意できなかったときに表示する。書いてあるとおりに実行すると、
    //! 自動で用意したものと同じものができる。
    use super::*;

    /// ja: タグが分かれば、そのタグの clone と lean-toolchain へのバージョンの書き込みを手順に含める
    #[story("G3")]
    #[test]
    fn タグが分かれば_そのタグの_clone_と_lean_toolchain_へのバージョンの書き込みを手順に含める() {
        let out = boot::manual_setup("/x/e", "leanprover/lean4:v4.33.1", Some("v4.33.0"));
        assert!(out.contains("--branch v4.33.0"), "{out}");
        assert!(
            out.contains("leanprover/lean4:v4.33.1 > /x/e/lean-toolchain"),
            "{out}"
        );
    }

    /// ja: タグが分からなければ、clone するタグをバージョン以下で一番新しいタグと書く
    #[story("G3")]
    #[test]
    fn タグが分からなければ_clone_するタグをバージョン以下で一番新しいタグと書く() {
        let out = boot::manual_setup("/x/e", "leanprover/lean4:v4.33.1", None);
        assert!(out.contains("v4.33.1 以下で一番新しいタグ"), "{out}");
    }
}

// ----------------------------------------------- エンジンを用意するテストのデータ

const TC: &str = "leanprover/lean4:v4.33.0";

/// clone と build の代わりをする git と lake。
///
/// git は呼ばれた引数を log に追記し、`ls-remote` なら tags を表示し、`clone` なら
/// clone 先のディレクトリを作る。lake は `build` なら repl を作り、`env` なら
/// LEAN_PATH を表示して count に 1 行追記する。
fn fake_git(log: &Path, tags: &[&str]) -> String {
    let lines = tags
        .iter()
        .map(|t| format!("printf 'a1\\trefs/tags/{t}\\n'"))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "echo \"$*\" >> {}\ncase \"$1\" in\n  ls-remote) {lines} ;;\n  clone) for a; do d=$a; done; mkdir -p \"$d\" ;;\nesac",
        log.display()
    )
}

fn fake_lake(count: &Path) -> String {
    format!(
        "case \"$1\" in\n  build) mkdir -p .lake/build/bin && : > .lake/build/bin/repl ;;\n  env) echo run >> {}; printf 'LEAN_PATH=/a\\n' ;;\nesac",
        count.display()
    )
}

/// git と lake の偽物を置き、エンジンの置き場所を dir の下にした Ctx。
fn setup_ctx(dir: &Path, tags: &[&str], vars: &[(&str, &str)]) -> Ctx {
    let path = fake_tools(
        dir,
        &[
            ("git", &fake_git(&dir.join("git.log"), tags)),
            ("lake", &fake_lake(&dir.join("lake.count"))),
        ],
    );
    let state = path_str(&dir.join("state"));
    let mut all = vec![("PATH", path.as_str()), ("XDG_STATE_HOME", state.as_str())];
    all.extend_from_slice(vars);
    ctx_with(&all, "/")
}

fn git_log(dir: &Path) -> String {
    fs::read_to_string(dir.join("git.log")).unwrap_or_default()
}

mod エンジンを用意するときの安全対策 {
    //! ja: エンジンを用意するときの安全対策
    //!
    //! leani が削除してよいのは、leani 自身が作ったディレクトリだけ。
    //! leani を 2 つ同時に実行してもよい。
    use super::*;

    /// ja: ビルドしていないエンジンを指定すると、作り直さずに未ビルドだと知らせる
    #[story("G3")]
    #[test]
    fn ビルドしていないエンジンを指定すると_作り直さずに未ビルドだと知らせる() {
        // build_engine は置き場所を作り直すので、ユーザーが指定した場所に対して
        // 実行してはならない。git も lake も無い PATH なので、作ろうとすれば失敗する。
        let dir = tmp();
        let ctx = ctx_with(&[("PATH", &path_str(dir.path()))], "/");
        let eng = toolchain_dir(dir.path(), "eng", TC);
        let why = setup_why(boot::ensure_engine(
            &ctx,
            &mut sink(),
            Some(&eng),
            TC,
            false,
        ));
        assert!(why.contains("未ビルド"), "{why}");
        assert!(Path::new(&eng).join("lean-toolchain").is_file());
    }

    /// ja: lean-toolchain の無いエンジンを指定すると、lean-toolchain を含む中止の理由を返す
    #[story("G3", "G4")]
    #[test]
    fn lean_toolchain_の無いエンジンを指定すると_lean_toolchain_を含む中止の理由を返す() {
        // 合わせられるバージョンはこのエンジンのものしかない。何も表示せずに elan の
        // デフォルトを使うと .olean を読み込めない。
        let dir = tmp();
        let ctx = ctx_with(
            &[("PATH", &tools_path(dir.path(), &["elan", "lake", "git"]))],
            "/",
        );
        let eng = dir.path().join("eng");
        fs::create_dir_all(eng.join(".lake/build/bin")).expect("mkdir");
        fs::write(eng.join(".lake/build/bin/repl"), "").expect("write");
        let cfg = EnvConfig::make(&ctx, "t", None, &[], None, Some(&path_str(&eng)));
        let why = config::problem(&ctx, &cfg).unwrap_or_default();
        assert!(why.contains("lean-toolchain"), "{why}");
    }

    /// ja: エンジンを用意すると、別の作業用のディレクトリでビルドしてから置き場所に移し、作業用のディレクトリを消す
    #[story("G3")]
    #[test]
    fn エンジンを用意すると_別の作業用のディレクトリでビルドしてから置き場所に移し_作業用のディレクトリを消す()
     {
        // leani を 2 つ同時に起動したとき、同じ作業用のディレクトリを使うと片方が
        // 起動できない。置き場所とは別の名前で作業して、終わったら消す。
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        let path = path_str(&dir.path().join("engine/v4.33.0"));
        boot::build_engine(&ctx, &mut sink(), &path, TC, "v4.33.0").expect("build");

        let log = git_log(dir.path());
        let work = log.trim().rsplit(' ').next().unwrap_or_default();
        assert!(
            work.starts_with(&format!("{path}.")) && work.ends_with(".tmp"),
            "{log}"
        );
        assert!(Path::new(&path).join(".lake/build/bin/repl").is_file());
        assert!(!Path::new(work).exists(), "作業中の置き場所が残っている");
    }

    /// ja: ビルドを終えたとき置き場所に別の leani のエンジンがあれば、それを残して作業用のディレクトリを消す
    #[story("G3")]
    #[test]
    fn ビルドを終えたとき置き場所に別の_leani_のエンジンがあれば_それを残して作業用のディレクトリを消す()
     {
        // 消すと、そのエンジンを使っている別の leani がエンジンを起動できなくなる。
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        let path = dir.path().join("engine/v4.33.0");
        fs::create_dir_all(path.join(".lake/build/bin")).expect("mkdir");
        fs::write(path.join(".lake/build/bin/repl"), "先にあったもの").expect("write");

        boot::build_engine(&ctx, &mut sink(), &path_str(&path), TC, "v4.33.0").expect("build");

        let repl = fs::read_to_string(path.join(".lake/build/bin/repl")).expect("read");
        assert_eq!(repl, "先にあったもの");
        let log = git_log(dir.path());
        let work = log.trim().rsplit(' ').next().unwrap_or_default();
        assert!(!Path::new(work).exists(), "作業中の置き場所が残っている");
    }
}

mod エンジンを自動で用意できないとき {
    //! ja: エンジンを自動で用意できないとき
    //!
    //! 初回の起動で通る処理。失敗しても、手動で用意する手順を表示する。
    use super::*;

    /// ja: repl のタグを取得できなければ、手動で用意する手順を含む中止の理由を返す
    #[story("G3")]
    #[test]
    fn repl_のタグを取得できなければ_手動で用意する手順を含む中止の理由を返す() {
        // 終わらない、git が無い、失敗する、の 3 つ。exec で sh ごと sleep にするのは、
        // kill したあとに sleep だけが残ってパイプを閉じないため。
        let dir = tmp();
        let fails = [Some("exec sleep 5"), None, Some("echo fatal >&2; exit 1")];
        for fail in fails {
            let git = fail.map(|body| ("git", body));
            let path = fake_tools(dir.path(), &git.into_iter().collect::<Vec<_>>());
            let mut ctx = ctx_with(&[("PATH", &path)], "/");
            ctx.setup_timeout = Duration::from_millis(200);
            let why = setup_why(boot::ensure_engine(&ctx, &mut sink(), None, TC, false));
            assert!(why.contains("手動で用意する場合"), "{why}");
            assert!(why.contains("git clone --branch"), "{why}");
            let _ = fs::remove_file(dir.path().join("bin/git"));
        }
    }

    /// ja: タグの取得中に Ctrl-C を押すと、手動の手順を付けずに中断する
    #[story("G3")]
    #[test]
    fn タグの取得中に_ctrl_c_を押すと_手動の手順を付けずに中断する() {
        // 利用者が止めたので、手動で用意する手順は要らない。
        let dir = tmp();
        let mark = dir.path().join("started");
        let path = fake_tools(dir.path(), &[("git", &hang_after(&mark))]);
        let ctx = ctx_with(&[("PATH", &path)], "/");
        let pressed = interrupt_when(&ctx, &mark);
        let got = boot::ensure_engine(&ctx, &mut sink(), None, TC, false);
        pressed.join().expect("join");
        assert_eq!(got, Err(EngineFault::Interrupted));
    }

    /// ja: コマンドが孫プロセスを起動していても、Ctrl-C を押すと孫プロセスごと止めて中断する
    #[story("G3")]
    #[test]
    fn コマンドが孫プロセスを起動していても_ctrl_c_を押すと孫プロセスごと止めて中断する() {
        // 偽の git が起動した孫プロセス (sleep) の pid を記録しておき、止めたあとに
        // 残っていないことを確かめる。孫が残ると出力のパイプを閉じないので、
        // 出力をためる読み取りが孫の終了まで待ち続ける。
        // シェルはファイルを作ってから書くので、pid は別のファイルに書いてから
        // mv で置く。直接書くと、空のファイルを読むことがある。
        let dir = tmp();
        let pidfile = path_str(&dir.path().join("grandchild.pid"));
        let body =
            format!("sleep 30 & echo $! > {pidfile}.tmp && mv {pidfile}.tmp {pidfile}; wait");
        let path = fake_tools(dir.path(), &[("git", &body)]);
        let mut ctx = ctx_with(&[("PATH", &path)], "/");
        // 時間切れでは止めず、Ctrl-C だけで止める。止める処理は時間切れと同じ。
        ctx.setup_timeout = Duration::from_secs(60);
        let flag = ctx.interrupted.clone();
        let task = thread::spawn(move || boot::ensure_engine(&ctx, &mut sink(), None, TC, false));

        let end = Instant::now() + Duration::from_secs(30);
        let pid = loop {
            let read = fs::read_to_string(&pidfile).ok();
            if let Some(pid) = read.and_then(|t| t.trim().parse::<i32>().ok()) {
                break pid;
            }
            assert!(Instant::now() < end, "孫プロセスが起動しない");
            thread::sleep(Duration::from_millis(10));
        };
        let stopped = Instant::now();
        flag.store(true, SeqCst);
        let got = task.join().expect("join");

        assert_eq!(got, Err(EngineFault::Interrupted));
        assert!(
            stopped.elapsed() < Duration::from_secs(3),
            "孫プロセスが終わるまで待った"
        );
        assert!(
            gone(pid, Duration::from_secs(1)),
            "孫プロセス {pid} が残っている"
        );
    }

    /// pid のプロセスが `within` のうちに消えるか。
    fn gone(pid: i32, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
            if !alive {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// ja: タグの一覧の refs/tags/ の行から、タグの名前だけを返す
    #[story("G3")]
    #[test]
    fn タグの一覧の_refs_tags_の行から_タグの名前だけを返す() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &["v4.33.0", "v4.34.0-rc1"], &[]);
        assert_eq!(
            boot::fetch_tags(&ctx).expect("fetch"),
            ["v4.33.0", "v4.34.0-rc1"]
        );
    }

    /// ja: toolchain をバージョンとして解釈できなければ、repl の master を clone する
    #[story("G3")]
    #[test]
    fn toolchain_をバージョンとして解釈できなければ_repl_の_master_を_clone_する() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &["v4.33.0"], &[]);
        boot::ensure_engine(&ctx, &mut sink(), None, "leanprover/lean4:nightly", false)
            .expect("ensure");
        let log = git_log(dir.path());
        assert!(log.contains("--branch master"), "{log}");
    }

    /// ja: repl にバージョンのタグが無ければ、clone せずにタグが無いことと手動の手順を知らせる
    #[story("G3", "G4")]
    #[test]
    fn repl_にバージョンのタグが無ければ_clone_せずにタグが無いことと手動の手順を知らせる() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &["v4.40.0"], &[]);
        let why = setup_why(boot::ensure_engine(&ctx, &mut sink(), None, TC, false));
        assert!(why.contains("repl に v4.33.0 用のタグが無い"), "{why}");
        assert!(why.contains("以下で一番新しいタグ"), "{why}");
        assert!(!git_log(dir.path()).contains("clone"), "ビルドしてしまった");
    }

    /// ja: LEANI_NO_SETUP があれば、--setup のときだけエンジンを用意する
    #[story("G3")]
    #[test]
    fn leani_no_setup_があれば_setup_のときだけエンジンを用意する() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &["v4.33.0"], &[("LEANI_NO_SETUP", "1")]);
        let why = setup_why(boot::ensure_engine(&ctx, &mut sink(), None, TC, false));
        assert!(why.contains("LEANI_NO_SETUP"), "{why}");
        assert_eq!(git_log(dir.path()), "", "git を呼んでしまった");

        // --setup で明示的に頼まれたときは用意する。
        let path = boot::ensure_engine(&ctx, &mut sink(), None, TC, true).expect("ensure");
        assert!(Path::new(&path).join(".lake/build/bin/repl").is_file());
    }

    /// ja: ビルドに失敗したら、選んだタグを書いた手動の手順を含む中止の理由を返す
    #[story("G3")]
    #[test]
    fn ビルドに失敗したら_選んだタグを書いた手動の手順を含む中止の理由を返す() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &["v4.32.0"], &[]);
        let git = fake_git(&dir.path().join("git.log"), &["v4.32.0"]);
        fake_tools(dir.path(), &[("git", &git), ("lake", "exit 1")]);
        let why = setup_why(boot::ensure_engine(&ctx, &mut sink(), None, TC, false));
        assert!(why.contains("--branch v4.32.0"), "{why}");
    }
}

mod lake_env_の取得 {
    //! ja: lake env の取得
    //!
    //! lake env の結果はキャッシュして、起動のたびに実行しない。
    use super::*;

    fn project(dir: &Path) -> String {
        let proj = dir.join("proj");
        fs::create_dir(&proj).expect("mkdir");
        path_str(&proj)
    }

    fn lake_count(dir: &Path) -> usize {
        fs::read_to_string(dir.join("lake.count"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// ja: Lake プロジェクトが無ければ、lake env を実行せずに空の環境変数を返す
    #[story("G1")]
    #[test]
    fn lake_プロジェクトが無ければ_lake_env_を実行せずに空の環境変数を返す() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        assert_eq!(
            boot::lake_env(&ctx, &mut sink(), None, TC),
            Ok(Default::default())
        );
        assert_eq!(lake_count(dir.path()), 0);
    }

    /// ja: エンジンの olean の場所を、lake env の LEAN_PATH か、プロジェクトが無ければ起動時の LEAN_PATH の先頭に足す
    #[story("G3", "G6")]
    #[test]
    fn エンジンの_olean_の場所を_lake_env_の_lean_path_か_プロジェクトが無ければ起動時の_lean_path_の先頭に足す()
     {
        // lake env に LEAN_PATH があればそれに、無ければ起動時の環境変数に足す。
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[("LEAN_PATH", "/inherited")]);
        let proj = project(dir.path());
        let lean_path = |project: Option<&str>| {
            let cfg = EnvConfig::make(&ctx, "t", project, &[], None, None);
            let env =
                leani::engine::proc_env(&ctx, &mut sink(), &cfg, TC, "/eng").expect("proc_env");
            env.get("LEAN_PATH").cloned().unwrap_or_default()
        };
        assert_eq!(lean_path(None), "/eng/.lake/build/lib/lean:/inherited");
        assert_eq!(lean_path(Some(&proj)), "/eng/.lake/build/lib/lean:/a");
    }

    /// ja: 同じプロジェクトで 2 回取得すると、2 回目は lake env を実行せずにキャッシュを返す
    #[story("G1", "G6")]
    #[test]
    fn 同じプロジェクトで_2_回取得すると_2_回目は_lake_env_を実行せずにキャッシュを返す() {
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        let proj = project(dir.path());
        let want: std::collections::BTreeMap<_, _> =
            [("LEAN_PATH".to_string(), "/a".to_string())].into();
        let mut out = sink();
        assert_eq!(
            boot::lake_env(&ctx, &mut out, Some(&proj), TC),
            Ok(want.clone())
        );
        assert_eq!(boot::lake_env(&ctx, &mut out, Some(&proj), TC), Ok(want));
        assert_eq!(lake_count(dir.path()), 1);
    }

    /// ja: lake が無いか lake env が失敗したら、そのことを理由として知らせる
    #[story("G4", "G6")]
    #[test]
    fn lake_が無いか_lake_env_が失敗したら_そのことを理由として知らせる() {
        let dir = tmp();
        let proj = project(dir.path());
        let fails = [
            (None, "実行できなかった"),
            (Some("echo boom >&2; exit 1"), "失敗した"),
        ];
        for (fail, why) in fails {
            let lake = fail.map(|body| ("lake", body));
            let path = fake_tools(dir.path(), &lake.into_iter().collect::<Vec<_>>());
            let state = path_str(&dir.path().join("state"));
            let ctx = ctx_with(&[("PATH", &path), ("XDG_STATE_HOME", &state)], "/");
            let got = setup_why(boot::lake_env(&ctx, &mut sink(), Some(&proj), TC));
            assert!(got.starts_with("lake env "), "{got}");
            assert!(got.contains(why), "{got}");
            let _ = fs::remove_file(dir.path().join("bin/lake"));
        }
    }

    /// ja: lake env を実行すると、Ctrl-C で中断できると表示する
    #[story("G6")]
    #[test]
    fn lake_env_を実行すると_ctrl_c_で中断できると表示する() {
        // 初回の lake env は依存パッケージを取得することがあり、何も表示しないと
        // 止まったように見える。
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        let proj = project(dir.path());
        let mut out = sink();
        boot::lake_env(&ctx, &mut out, Some(&proj), TC).expect("lake env");
        let shown = String::from_utf8_lossy(&out);
        assert!(shown.contains("Ctrl-C で中断できる"), "{shown}");
    }

    /// ja: lake env がエンジンを用意するときの時間の上限より長くかかっても、待って結果を返す
    #[story("G6")]
    #[test]
    fn lake_env_がエンジンを用意するときの時間の上限より長くかかっても_待って結果を返す() {
        // 依存パッケージの取得は、外部との通信のタイムアウトより長くかかることがある。
        let dir = tmp();
        let proj = project(dir.path());
        let lake = "sleep 1; printf 'LEAN_PATH=/a\\n'";
        let path = fake_tools(dir.path(), &[("lake", lake)]);
        let state = path_str(&dir.path().join("state"));
        let mut ctx = ctx_with(&[("PATH", &path), ("XDG_STATE_HOME", &state)], "/");
        ctx.setup_timeout = Duration::from_millis(200);
        let got = boot::lake_env(&ctx, &mut sink(), Some(&proj), TC).expect("lake env");
        assert_eq!(got.get("LEAN_PATH").map(String::as_str), Some("/a"));
    }

    /// ja: lake env の実行中に Ctrl-C を押すと、中断する
    #[story("G6")]
    #[test]
    fn lake_env_の実行中に_ctrl_c_を押すと_中断する() {
        let dir = tmp();
        let proj = project(dir.path());
        let mark = dir.path().join("started");
        let path = fake_tools(dir.path(), &[("lake", &hang_after(&mark))]);
        let state = path_str(&dir.path().join("state"));
        let ctx = ctx_with(&[("PATH", &path), ("XDG_STATE_HOME", &state)], "/");
        let pressed = interrupt_when(&ctx, &mark);
        let got = boot::lake_env(&ctx, &mut sink(), Some(&proj), TC);
        pressed.join().expect("join");
        assert_eq!(got, Err(EngineFault::Interrupted));
    }

    /// ja: lake env の結果を保存できなければ、保存できなかったと知らせて一時ファイルを残さない
    #[story("G6")]
    #[test]
    fn lake_env_の結果を保存できなければ_保存できなかったと知らせて一時ファイルを残さない() {
        // キャッシュの置き場所にディレクトリがあると rename できない。
        let dir = tmp();
        let ctx = setup_ctx(dir.path(), &[], &[]);
        let proj = project(dir.path());
        let key = sha1_smol::Sha1::from(format!("{proj}\n{TC}"))
            .digest()
            .to_string();
        let cache = format!("{}/lake-env/proj-{}", ctx.state, &key[..12]);
        fs::create_dir_all(&cache).expect("mkdir");

        let got = setup_why(boot::lake_env(&ctx, &mut sink(), Some(&proj), TC));
        assert!(got.contains("保存できなかった"), "{got}");
        let left = fs::read_dir(format!("{}/lake-env", ctx.state))
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(left, 0, "一時ファイルが残っている");
    }
}

const POS_OUT: &str = r#"{"pos": {"line": 99, "column": 0}, "endPos": {"line": 99, "column": 5}}"#;

/// src の中の nth 番目 (0 始まり) の word を、repl と同じ {line, column} で指す。
/// 桁はコードポイント単位。
fn mark(src: &str, word: &str, nth: usize) -> Json {
    let at = src
        .match_indices(word)
        .nth(nth)
        .map(|(i, _)| i)
        .expect("word が無い");
    let line = src[..at].matches('\n').count() + 1;
    let col = src[..at].rsplit('\n').next().unwrap_or("").chars().count();
    let len = word.chars().count();
    json!({
        "pos": {"line": line, "column": col},
        "endPos": {"line": line, "column": col + len},
    })
}

mod 証明モードのタクティクの記録 {
    //! ja: 証明モードのタクティクの記録
    use super::*;

    fn start() -> Proof {
        Proof::new(0, vec!["⊢ p ∧ q".to_string()], 1)
    }

    fn strings(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    /// ja: タクティクを進めると、前の状態とゴールを積み、スクリプトにタクティクを足す
    #[story("E1")]
    #[test]
    fn タクティクを進めると_前の状態とゴールを積み_スクリプトにタクティクを足す() {
        let got = pure::tactic_step(&start(), 3, &strings(&["⊢ p", "⊢ q"]), "constructor");
        assert_eq!(
            (got.state, &got.goals, got.generation),
            (3, &strings(&["⊢ p", "⊢ q"]), 1)
        );
        assert_eq!(got.script, strings(&["constructor"]));
        assert_eq!(got.stack, [(0, strings(&["⊢ p ∧ q"]))]);
    }

    /// ja: 取り消すと状態とゴールとスクリプトを前に戻し、戻す先が無ければ None を返す
    #[story("E1")]
    #[test]
    fn 取り消すと状態とゴールとスクリプトを前に戻し_戻す先が無ければ_none_を返す() {
        let step = pure::tactic_step(&start(), 3, &strings(&["⊢ p", "⊢ q"]), "constructor");
        assert_eq!(pure::tactic_undo(&step), Some(start()));
        assert_eq!(pure::tactic_undo(&start()), None);
    }
}

mod 証明モードで送るタクティク {
    //! ja: 証明モードで送るタクティク
    use super::*;

    /// ja: タクティクを括弧で囲み、括弧はそれぞれ別の行に置く
    #[story("E1")]
    #[test]
    fn タクティクを括弧で囲み_括弧はそれぞれ別の行に置く() {
        assert_eq!(
            pure::grouped_tactic("constructor; rfl -- c"),
            "(\nconstructor; rfl -- c\n)"
        );
    }

    /// ja: 完結判定にエラーがあれば、パースエラーを完結判定のエラーに置き換え、位置を by の行と字下げの分だけ戻す
    #[story("E1")]
    #[test]
    fn 完結判定にエラーがあれば_パースエラーを完結判定のエラーに置き換え_位置を_by_の行と字下げの分だけ戻す()
     {
        let probe = json!({"tac": {"ok": false, "err": "<input>:2:6: expected end of input"}});
        assert_eq!(
            pure::tactic_parse_error("Lean error:\n<input>:1:4: expected ')'", Some(&probe)),
            "Lean error:\n<input>:1:4: expected end of input"
        );
    }

    /// ja: 完結判定にエラーが無ければ、パースエラーの行を括弧の行の分だけ戻し、位置の無いメッセージはそのまま返す
    #[story("E1")]
    #[test]
    fn 完結判定にエラーが無ければ_パースエラーの行を括弧の行の分だけ戻し_位置の無いメッセージはそのまま返す()
     {
        assert_eq!(
            pure::tactic_parse_error("Lean error:\n<input>:2:17: expected ')'", None),
            "Lean error:\n<input>:1:17: expected ')'"
        );
        let ok = json!({"tac": {"ok": true}});
        assert_eq!(
            pure::tactic_parse_error("Unknown proof state", Some(&ok)),
            "Unknown proof state"
        );
    }
}

mod 証明モードを終えるコマンドの判定 {
    //! ja: 証明モードを終えるコマンドの判定
    use super::*;

    /// ja: :done と :q と :quit の行には true を返し、ほかのコマンドの行には false を返す
    #[story("E1")]
    #[test]
    fn done_と_q_と_quit_の行には_true_を返し_ほかのコマンドの行には_false_を返す() {
        for line in [":done", ":q", ":quit", ":q  "] {
            assert!(pure::ends_proof(line), "{line:?}");
        }
        for line in [":goals", ":qq", ":undo", "q", "exact rfl"] {
            assert!(!pure::ends_proof(line), "{line:?}");
        }
    }
}

mod sorry_の置き換え {
    //! ja: sorry の置き換え
    //!
    //! repl の pos / endPos で切り出してスクリプトに置き換える。桁はコードポイント
    //! 単位で、`pure::offset` が byte の位置に直す。
    use super::*;

    fn splice(src: &str, word: &str, script: &str) -> Option<String> {
        pure::splice_sorry(src, &mark(src, word, 0), script)
    }

    /// ja: sorry の前に日本語があっても、位置どおりに sorry を置き換える
    #[story("E3")]
    #[test]
    fn sorry_の前に日本語があっても_位置どおりに_sorry_を置き換える() {
        let src = "theorem a : True := by /- あいう -/ sorry";
        assert_eq!(
            splice(src, "sorry", "trivial").as_deref(),
            Some("theorem a : True := by /- あいう -/ trivial")
        );
    }

    /// ja: 単独の行にある sorry は、インデントを変えずに置き換える
    #[story("E3")]
    #[test]
    fn 単独の行にある_sorry_は_インデントを変えずに置き換える() {
        // 空白を詰めるとインデントが浅くなり、内側の by ブロックの外に出てしまう。
        let src = "example : True := by\n  have h : True := by\n    sorry\n  exact h";
        assert_eq!(
            splice(src, "sorry", "trivial").as_deref(),
            Some("example : True := by\n  have h : True := by\n    trivial\n  exact h")
        );
    }

    /// ja: 複数行のスクリプトは、各行を sorry の桁にそろえる
    #[story("E3")]
    #[test]
    fn 複数行のスクリプトは_各行を_sorry_の桁にそろえる() {
        let src = "example : True := by\n  have h : True := by\n    sorry\n  exact h";
        assert_eq!(
            splice(src, "sorry", "constructor\n-- おわり").as_deref(),
            Some(concat!(
                "example : True := by\n",
                "  have h : True := by\n",
                "    constructor\n",
                "    -- おわり\n",
                "  exact h",
            ))
        );
    }

    /// ja: 行の途中の sorry を複数行のスクリプトにすると、スクリプトを by の次の行に下げる
    #[story("E3")]
    #[test]
    fn 行の途中の_sorry_を複数行のスクリプトにすると_スクリプトを_by_の次の行に下げる() {
        let src = "theorem t (n : Nat) : n + 0 = n := by sorry";
        assert_eq!(
            splice(src, "sorry", "induction n with\n| zero => rfl").as_deref(),
            Some("theorem t (n : Nat) : n + 0 = n := by\n  induction n with\n  | zero => rfl")
        );
    }

    /// ja: 匿名コンストラクタの中の sorry は、空白を足さずに置き換える
    #[story("E3")]
    #[test]
    fn 匿名コンストラクタの中の_sorry_は_空白を足さずに置き換える() {
        let src = "example : True ∧ True := ⟨by sorry, by trivial⟩";
        assert_eq!(
            splice(src, "sorry", "trivial").as_deref(),
            Some("example : True ∧ True := ⟨by trivial, by trivial⟩")
        );
    }

    /// ja: 複数行の文字列を含むスクリプトでは、文字列の外の行だけにインデントを付ける
    #[story("E3")]
    #[test]
    fn 複数行の文字列を含むスクリプトでは_文字列の外の行だけにインデントを付ける() {
        // 文字列の 2 行目に空白を足すと、文字列の値が変わる。
        let src = "def s : String := by\n  sorry";
        assert_eq!(
            splice(src, "sorry", "exact \"a\nb\"\n-- c").as_deref(),
            Some("def s : String := by\n  exact \"a\nb\"\n  -- c")
        );
        let src = "def s : String := by sorry";
        assert_eq!(
            splice(src, "sorry", "exact \"a\nb\"").as_deref(),
            Some("def s : String := by\n  exact \"a\nb\"")
        );
    }

    /// ja: 文字列の中で始まる行を除いて、各行にインデントを付ける
    #[story("A1", "E3")]
    #[test]
    fn 文字列の中で始まる行を除いて_各行にインデントを付ける() {
        let src = "f \"a\\\"\nb\" r#\"c\n\"d\"#\nx";
        assert_eq!(pure::outside_strings(src), [true, false, false, true]);
        assert_eq!(
            pure::indent_code(src, "  "),
            "  f \"a\\\"\nb\" r#\"c\n\"d\"#\n  x"
        );
    }

    /// ja: コメントの中の引用符のあとの行を、文字列の外と判定する
    #[story("A1", "E3")]
    #[test]
    fn コメントの中の引用符のあとの行を_文字列の外と判定する() {
        let src = "/- \" -/ -- \"\nx";
        assert_eq!(pure::outside_strings(src), [true, true]);
    }

    /// ja: 文字のリテラルと名前のエスケープの中の引用符のあとの行を、文字列の外と判定する
    #[story("A1", "E3")]
    #[test]
    fn 文字のリテラルと名前のエスケープの中の引用符のあとの行を_文字列の外と判定する() {
        let src = "'\"' «x\"»\nx";
        assert_eq!(pure::outside_strings(src), [true, true]);
    }

    /// ja: 補間の中の文字列が閉じても、外側の文字列はまだ閉じていないと判定する
    #[story("A1", "E3")]
    #[test]
    fn 補間の中の文字列が閉じても_外側の文字列はまだ閉じていないと判定する() {
        let src = "s!\"{\"e\nf\"}\ng\"\nx";
        assert_eq!(pure::outside_strings(src), [true, false, false, true]);
    }

    /// ja: 行の中で閉じない名前のエスケープは、行末で終わったと判定する
    #[story("A1", "E3")]
    #[test]
    fn 行の中で閉じない名前のエスケープは_行末で終わったと判定する() {
        let src = "«y\n\"a\nb\"";
        assert_eq!(pure::outside_strings(src), [true, true, false]);
    }

    /// ja: どの入力でも、行の数と同じ数の判定を返す
    #[story("A1", "E3")]
    #[proptest]
    fn どの入力でも_行の数と同じ数の判定を返す(
        #[strategy("[a\"'r#«»{}!/\\\\\\- \n]{0,40}")] src: String,
    ) {
        // `outside_strings` の返す値が行の数より少ないと、`indent_code` の出力から
        // 後ろの行が消える。
        prop_assert_eq!(pure::outside_strings(&src).len(), src.split('\n').count());
        prop_assert_eq!(pure::indent_code(&src, ""), src);
    }

    /// ja: 位置が sorry を指していなければ、置き換えずに None を返す
    #[story("E3")]
    #[test]
    fn 位置が_sorry_を指していなければ_置き換えずに_none_を返す() {
        let src = "example : True := by trivial";
        // 位置は合っているが指しているのは sorry ではない / 行が無い。
        assert_eq!(splice(src, "trivial", "rfl"), None);
        let out: Json = serde_json::from_str(POS_OUT).expect("POS_OUT");
        assert_eq!(pure::splice_sorry(src, &out, "rfl"), None);
        let none = json!({"pos": null, "endPos": null});
        assert_eq!(pure::splice_sorry(src, &none, "trivial"), None);
    }

    /// ja: どの行と桁でも、その文字の byte の位置を返す
    #[story("E3")]
    #[proptest]
    fn どの行と桁でも_その文字の_byte_の位置を返す(
        #[strategy(prop::collection::vec("[ab \tあ]{0,4}", 1..=5))] lines: Vec<String>,
        #[strategy(0..100usize)] n: usize,
        #[strategy(0..100usize)] col: usize,
    ) {
        // splice_sorry が切る位置はこれで決まる。1 桁ずれると sorry の途中で
        // 切ってしまう。桁は文字の数で、返すのは byte の位置。
        let src = lines.join("\n");
        let n = n % lines.len();
        let col = col % (lines[n].chars().count() + 1);
        let i = pure::offset(&src, Some(&json!({"line": n + 1, "column": col})));
        prop_assert!(i.is_some());
        let rest = src[i.unwrap_or(0)..].split('\n').next().unwrap_or("");
        let want: String = lines[n].chars().skip(col).collect();
        prop_assert_eq!(rest, want);
    }

    /// ja: sorry の前後がどんな行でも、前後を書き換えずに sorry だけを置き換える
    #[story("E3")]
    #[proptest]
    fn sorry_の前後がどんな行でも_前後を書き換えずに_sorry_だけを置き換える(
        #[strategy(decoys())] before: Vec<&'static str>,
        #[strategy(prop::sample::select(vec!["", "  ", "    ", "  exact ⟨"]))] pad: &'static str,
        #[strategy(decoys())] after: Vec<&'static str>,
        #[strategy(prop::sample::select(vec!["rfl", "induction n with\n| zero => rfl"]))]
        script: &'static str,
    ) {
        // 前後にコメントとして "sorry" を混ぜる。"sorry" の出現を数えて位置を
        // 決めていると、そちらを切ってしまう。位置で切り出している限り、前後は
        // 1 文字も変わらない。
        let line = format!("{pad}sorry");
        let src = [before.as_slice(), &[line.as_str()], after.as_slice()]
            .concat()
            .join("\n");
        let row = before.len() + 1;
        let col = pad.chars().count();
        let sy = json!({
            "pos": {"line": row, "column": col},
            "endPos": {"line": row, "column": col + "sorry".len()},
        });
        let a = pure::offset(&src, sy.get("pos")).unwrap_or(0);
        let b = pure::offset(&src, sy.get("endPos")).unwrap_or(0);
        let got = pure::splice_sorry(&src, &sy, script);

        prop_assert!(got.is_some());
        let got = got.unwrap_or_default();
        prop_assert!(got.ends_with(&src[b..]));
        // 行の途中にある sorry を複数行のスクリプトで置き換えるときは、sorry の手前の
        // 空白を取り除き、スクリプトを by の次の行から書く。
        prop_assert!(got.starts_with(src[..a].trim_end_matches([' ', '\t'])));
    }
}

mod ファイルの_import {
    //! ja: ファイルの import
    //!
    //! :save のヘッダに書き戻すため、読み込んだファイルの import を記録する。
    use super::*;

    /// ja: import の行から module の名前だけを返す
    #[story("B3", "B4")]
    #[test]
    fn import_の行から_module_の名前だけを返す() {
        let src = "import Lean.Elab\nimport  Std\n\ndef a := 1\n-- import Nope\n";
        assert_eq!(pure::import_lines(src), ["Lean.Elab", "Std"]);
    }

    /// ja: 宣言と、module の名前の無い import しか無ければ、空を返す
    #[story("B3")]
    #[test]
    fn 宣言と_module_の名前の無い_import_しか無ければ_空を返す() {
        assert!(pure::import_lines("def a := 1\nimport\n").is_empty());
    }

    /// ja: コメントの中の import は数えず、import を取り除くときも残す
    #[story("B3", "B4")]
    #[test]
    fn コメントの中の_import_は数えず_import_を取り除くときも残す() {
        // ヘッダに書くと repl はヘッダ全体を捨てて起動するので、書き出したファイルは
        // :l でも lean でもエラーになる。import 行を取り除く処理も doc コメントの
        // 中身を変える。
        let src = "/-\nimport Nope.NotAModule\n-/\n-- import Also.Not\nimport Std\n";
        assert_eq!(pure::import_lines(src), ["Std"]);
        assert!(pure::strip_imports(src).contains("import Nope.NotAModule"));
        assert!(!pure::strip_imports(src).contains("import Std"));
    }

    /// ja: 宣言のあとの import しか無ければ、空を返す
    #[story("B3")]
    #[test]
    fn 宣言のあとの_import_しか無ければ_空を返す() {
        // Lean も先頭以外の import を認めない。数えると :save のヘッダが増える。
        assert!(pure::import_lines("def a := 1\nimport Std\n").is_empty());
    }

    /// ja: 入れ子のコメントが閉じたあとの import だけを返す
    #[story("B4")]
    #[test]
    fn 入れ子のコメントが閉じたあとの_import_だけを返す() {
        let src = "/- /- import In.Nest -/ import Still.In -/\nimport Real\n";
        assert_eq!(pure::import_lines(src), ["Real"]);
    }

    /// ja: 行の中にブロックコメントがあっても、import の module の名前を返す
    #[story("B4")]
    #[test]
    fn 行の中にブロックコメントがあっても_import_の_module_の名前を返す() {
        let src = "import A /- c -/\n/- c -/ import B\n/- c -/\nimport C -- m\ndef x := 1";
        assert_eq!(pure::import_lines(src), ["A", "B", "C"]);
        assert_eq!(pure::strip_imports(src).trim(), "/- c -/\ndef x := 1");
    }

    /// ja: 名前のエスケープの中に -- や /- があっても、その名前を返す
    #[story("B4")]
    #[test]
    fn 名前のエスケープの中に_や_があっても_その名前を返す() {
        let src = "import «A--B»\nimport «C/-D» -- m\ndef x := 1";
        assert_eq!(pure::import_lines(src), ["«A--B»", "«C/-D»"]);
        assert_eq!(pure::strip_imports(src).trim(), "def x := 1");
    }

    /// ja: public や meta や all の付いた import から module の名前を返す
    #[story("B4")]
    #[test]
    fn public_や_meta_や_all_の付いた_import_から_module_の名前を返す() {
        let src = "module\n\npublic import Lean.Elab\nmeta import all Std\nimport all Foo\n\
                   public meta import Bar\ndef x := 1";
        assert_eq!(pure::import_lines(src), ["Lean.Elab", "Std", "Foo", "Bar"]);
        assert_eq!(
            pure::scan_header(src).0.imports,
            [
                "public import Lean.Elab",
                "meta import all Std",
                "import all Foo",
                "public meta import Bar"
            ]
        );
        // module の行も取り除く。既存の環境の上では module を宣言できない。
        assert_eq!(pure::strip_imports(src).trim(), "def x := 1");
    }

    /// ja: コメントの付いた module の行を module の宣言と判定する
    #[story("B4")]
    #[test]
    fn コメントの付いた_module_の行を_module_の宣言と判定する() {
        let src = "module -- メモ\nimport Std\ndef x := 1";
        assert!(pure::scan_header(src).0.module);
        assert_eq!(pure::strip_imports(src).trim(), "def x := 1");
        assert!(!pure::scan_header("modules\ndef x := 1").0.module);
    }

    /// ja: ファイルが module なら、足す import を module の行の後ろに public で置く
    #[story("B4")]
    #[test]
    fn ファイルが_module_なら_足す_import_を_module_の行の後ろに_public_で置く() {
        let probe = "import Lean\n";
        let cfg = "import Foo\n";
        let got = pure::with_header("-- メモ\nmodule\nimport Std\ndef a := 1", probe, cfg);
        assert!(
            got.starts_with("module\npublic import Lean\nimport Std\n"),
            "{got}"
        );
        assert!(!got.contains("import Foo"), "{got}");
        assert_eq!(got.matches("module").count(), 1, "{got}");
        assert!(
            got.contains("-- メモ") && got.ends_with("def a := 1"),
            "{got}"
        );

        // module でなければ、今までどおり先頭に足す。ファイルに import があれば、
        // 設定の import は足さない。
        assert_eq!(
            pure::with_header("def a := 1", probe, cfg),
            "import Lean\nimport Foo\ndef a := 1"
        );
        assert_eq!(
            pure::with_header("import Std\ndef a := 1", probe, cfg),
            "import Lean\nimport Std\ndef a := 1"
        );
    }

    /// ja: どのヘッダでも、本物の import 行だけを数え、取り除くと import が残らない
    #[story("B3", "B4")]
    #[proptest]
    fn どのヘッダでも_本物の_import_行だけを数え_取り除くと_import_が残らない(
        #[strategy(prop::collection::vec(prop::sample::select(HEADERS.to_vec()), 0..=12))]
        lines: Vec<&'static str>,
    ) {
        let src = lines.join("\n");
        let (head, at) = pure::scan_header(&src);
        let stripped = pure::strip_imports(&src);

        let imports = at.iter().filter(|&&n| lines[n].trim() != "module");
        prop_assert_eq!(head.imports.len(), imports.count());
        // コメントの中の import を取り出していない。取り出すと :save した
        // ファイルがおかしくなる。
        let header_line = |n: &usize| {
            let first = lines[*n].split_whitespace().next();
            matches!(first, Some("import" | "public" | "meta" | "module"))
        };
        prop_assert!(at.iter().all(header_line));
        // 取り除いたあとに新しい import 行が現れることはない。ヘッダの終わりは
        // 変わらないので、1 回ですべて取り除ける。
        prop_assert!(pure::import_lines(&stripped).is_empty());
    }
}

mod 履歴ファイルの形式 {
    //! ja: 履歴ファイルの形式
    //!
    //! prompt_toolkit の形式の履歴ファイルを読む純粋関数。
    use super::*;
    use leani_core::history::history_strings;

    /// ja: CRLF で書かれた履歴からは、行末の CR を外した入力を返す
    #[story("F3")]
    #[test]
    fn crlf_で書かれた履歴からは_行末の_cr_を外した入力を返す() {
        // CRLF で書かれた履歴をそのまま読むと、呼び出した入力の各行の末尾に \r が
        // 付いたままエンジンに送られる。
        let text = "\r\n# 2026-10-26 12:34:56\r\n+def f : Nat -> Nat\r\n+  | 0 => 1\r\n";
        assert_eq!(history_strings(text), ["def f : Nat -> Nat\n  | 0 => 1"]);
    }
}

mod 略記の展開 {
    //! ja: 略記の展開
    //!
    //! `\name` を Lean の記号に変換する。変換は space か Tab で確定し、キー入力の
    //! たびには確認しない。
    use super::*;

    /// ja: 末尾の略記の名前を記号に変換する
    #[story("C5")]
    #[test]
    fn 末尾の略記の名前を記号に変換する() {
        assert_eq!(expand_abbrev("a \\to"), Some(("→", 3)));
        assert_eq!(expand_abbrev("x\\dot"), Some(("·", 4)));
    }

    /// ja: 短い略記で始まる長い略記は、長い略記として変換する
    #[story("C5")]
    #[test]
    fn 短い略記で始まる長い略記は_長い略記として変換する() {
        // `\a` も `\all` も `\alpha` も表にある。キー入力のたびに確定すると `\a` の
        // 時点で変換されてしまい、長いほうを入力できなくなる。
        assert_eq!(expand_abbrev("\\a"), Some(("α", 2)));
        assert_eq!(expand_abbrev("\\all"), Some(("∀", 4)));
        assert_eq!(expand_abbrev("\\alpha"), Some(("α", 6)));
    }

    /// ja: めったに使わない略記を変換する
    #[story("C5")]
    #[test]
    fn めったに使わない略記を変換する() {
        // 表には VS Code の Lean 拡張の略記をほぼすべて (1829 件) 含めている。
        assert_eq!(expand_abbrev("\\frown"), Some(("⌢", 6)));
        assert_eq!(expand_abbrev("\\Gangia"), Some(("Ϫ", 7)));
    }

    /// ja: 表に無い名前と、略記の無い入力には None を返す
    #[story("C5")]
    #[test]
    fn 表に無い名前と_略記の無い入力には_none_を返す() {
        assert_eq!(expand_abbrev("\\nosuch"), None);
        assert_eq!(expand_abbrev("1 + 1"), None);
    }

    /// ja: 略記の名前のあとに記号が続けば、None を返す
    #[story("C5")]
    #[test]
    fn 略記の名前のあとに記号が続けば_none_を返す() {
        // `\to)` 全体で表を検索する。`"\t"` のような文字列を ▸ に変換しない。
        assert_eq!(expand_abbrev("(\\to)"), None);
        assert_eq!(expand_abbrev("\"\\t\""), None);
    }

    /// ja: 表のどの略記でも、手前に何があっても記号に変換する
    #[story("C5")]
    #[proptest]
    fn 表のどの略記でも_手前に何があっても記号に変換する(
        #[strategy(abbrev_keys())] key: &'static str,
        #[strategy("[^\\\\]{0,8}")] head: String,
    ) {
        // 例に書けるのは数件。1829 件すべてが同じ規則で変換できることはここで確認する。
        // 入力位置の手前に何が書いてあっても、直前の `\` より後ろだけをキーにする。
        let want = (ABBREV[key].as_str(), key.len() + 1);
        prop_assert_eq!(expand_abbrev(&format!("{head}\\{key}")), Some(want));
    }
}

mod 略記の候補 {
    //! ja: 略記の候補
    //!
    //! Tab で略記を補完するときに、カーソルの手前の `\name` から記号の候補を作る。
    use super::*;

    /// ja: カーソルの手前の略記の名前を返す
    #[story("C8", "J2")]
    #[test]
    fn カーソルの手前の略記の名前を返す() {
        assert_eq!(abbrev_head("theorem x : p \\to"), Some("to"));
        assert_eq!(abbrev_head("(\\."), Some("."));
        assert_eq!(abbrev_head("\\"), Some(""));
    }

    /// ja: 略記の途中でなければ None を返す
    #[story("C8", "J2")]
    #[test]
    fn 略記の途中でなければ_none_を返す() {
        assert_eq!(abbrev_head("Nat.suc"), None);
        assert_eq!(abbrev_head("\\to x"), None, "空白のあとは略記ではない");
    }

    /// ja: 文字列のエスケープのあとの名前は、略記ではなく名前を補完の対象として返す
    #[story("D1")]
    #[test]
    fn 文字列のエスケープのあとの名前は_略記ではなく名前を補完の対象として返す() {
        // `\n",Nat.su` で始まる略記は無いので、`\` から後ろは略記ではない。
        let text = r#"#eval ("a\n",Nat.su"#;
        assert_eq!(
            pure::completion_target(text),
            Target::Name {
                start: text.len() - "Nat.su".len(),
                prefix: "Nat.su".to_string()
            }
        );
    }

    /// ja: 名前と一致する略記の記号を先頭に置き、名前で始まる略記の記号を含める
    #[story("C8", "J2")]
    #[test]
    fn 名前と一致する略記の記号を先頭に置き_名前で始まる略記の記号を含める() {
        // `\a` は α になる。`\all` の ∀ などはそのあとに続く。
        let got = abbrev_candidates("a");
        assert_eq!(got.first(), Some(&"α"), "{got:?}");
        assert!(got.contains(&"∀"), "{got:?}");
    }
}

mod 定理検索 {
    //! ja: 定理検索
    //!
    //! loogle に問い合わせた結果を表示用の形に整形する。
    //! 外部と通信する部分だけが副作用を持ち、整形は純粋関数で行う。
    use super::*;

    fn hits() -> Json {
        json!([
            {
                "name": "List.map",
                "type": " (f : α → β) : List α → List β",
                "module": "Init.Prelude",
            },
            {
                "name": "List.mapTR",
                "type": " (f : α → β) : List α → List β",
                "module": "Init.Data.List.Basic",
            },
        ])
    }

    /// 10 件、幅 100 で整形する。
    fn text(got: &Json) -> String {
        pure::loogle_text(got, 10, 100, Style::PLAIN)
    }

    /// ja: 件数と、名前と型と、定義されている module を表示する
    #[story("D4")]
    #[test]
    fn 件数と_名前と型と_定義されている_module_を表示する() {
        let out = text(&json!({"count": 2, "hits": hits()}));
        let out: Vec<&str> = out.split('\n').collect();
        assert_eq!(out[0], "2 件");
        // `type` は先頭に空白が付いているので、`name : type` の形に整形する。
        assert_eq!(out[1], "List.map : (f : α → β) : List α → List β");
        // どの module にあるかも表示する。今の環境に無い名前も結果に含まれるため。
        assert_eq!(out[2], "  Init.Prelude");
        assert!(out[3].starts_with("List.mapTR : "), "{}", out[3]);
    }

    /// ja: 件数を絞ったときは、全体の件数と表示した件数を表示する
    #[story("D4")]
    #[test]
    fn 件数を絞ったときは_全体の件数と表示した件数を表示する() {
        // loogle は結果を 200 件で打ち切って返すので、count は hits より多いことがある。
        let got = json!({"count": 360, "hits": hits()});
        let head = pure::loogle_text(&got, 1, 100, Style::PLAIN);
        assert_eq!(head.split('\n').next(), Some("360 件 (先頭 1 件)"));
        let all = text(&json!({"count": 2, "hits": hits()}));
        assert_eq!(all.matches('\n').count(), 4);
    }

    /// ja: 端末の幅より長い行は、幅に合わせて … で切り詰める
    #[story("D4")]
    #[test]
    fn 端末の幅より長い行は_幅に合わせて_で切り詰める() {
        // 折り返すと 1 件 2 行の並びが崩れて、どの型がどの名前のものか分からない。
        let got = json!({
            "count": 1,
            "hits": [{"name": "X", "type": format!(" {}", "a".repeat(200)), "module": "M"}],
        });
        let out = pure::loogle_text(&got, 10, 40, Style::PLAIN);
        let line = out.split('\n').nth(1).unwrap_or("");
        assert_eq!(line.chars().count(), 40);
        assert!(line.ends_with('…'), "{line}");
    }

    /// ja: 結果が 0 件なら、見つからなかったと表示する
    #[story("D4")]
    #[test]
    fn 結果が_0_件なら_見つからなかったと表示する() {
        assert_eq!(text(&json!({"count": 0, "hits": []})), "見つからなかった");
    }

    /// ja: loogle のエラーは翻訳せずに表示し、候補を添える
    #[story("D4")]
    #[test]
    fn loogle_のエラーは翻訳せずに表示し_候補を添える() {
        // loogle の文言は Lean のパーサのもの。日本語にすると元の位置情報が消える。
        let got = json!({"error": "unknown identifier 'Nope'", "suggestions": ["\"Nope\""]});
        let out = text(&got);
        assert_eq!(
            out.split('\n').collect::<Vec<_>>(),
            ["loogle: unknown identifier 'Nope'", "もしかして: \"Nope\""]
        );
    }

    /// 1 回だけ応答するローカルの HTTP サーバ。
    /// URL と、受け取ったリクエストの 1 行目を返す受け口を返す。
    fn serve(status: &'static str, body: &'static str) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/json", listener.local_addr().expect("addr"));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(sock.try_clone().expect("clone"));
            let mut first = String::new();
            reader.read_line(&mut first).expect("request line");
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line.trim() != "" {
                line.clear();
            }
            let _ = write!(
                sock,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tx.send(first.trim_end().to_string());
        });
        (url, rx)
    }

    fn ask(url: &str, query: &str) -> Result<Json, SearchError> {
        search::loogle(url, query, Duration::from_secs(5))
    }

    /// ja: クエリの記号を URL エンコードして送る
    #[story("D4")]
    #[test]
    fn クエリの記号を_url_エンコードして送る() {
        // `?a + ?b` の `+` をそのまま URL に含めると、loogle 側では空白として
        // 解釈される。
        let (url, got) = serve("200 OK", r#"{"count": 0, "hits": []}"#);
        ask(&url, "?a + ?b").expect("loogle");
        let line = got.recv().expect("request");
        assert!(line.starts_with("GET /json?q=%3Fa%20%2B%20%3Fb "), "{line}");
    }

    /// ja: 接続できなければ SearchError を返す
    #[story("D4")]
    #[test]
    fn 接続できなければ_searcherror_を返す() {
        // ネットワークの問題で REPL を終了させない。呼び出し側がエラーを受け取って
        // 1 行で報告する。
        let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/json", closed.local_addr().expect("addr"));
        drop(closed);
        assert!(ask(&url, "Nat").is_err());
    }

    /// ja: HTTP のエラーは、コードと理由を SearchError として返す
    #[story("D4", "F4")]
    #[test]
    fn http_のエラーは_コードと理由を_searcherror_として返す() {
        let (url, _) = serve("503 Service Unavailable", "");
        let err = ask(&url, "Nat").expect_err("503");
        assert_eq!(err.to_string(), "503 Service Unavailable");
    }

    /// ja: 応答が JSON のオブジェクトでなければ SearchError を返す
    #[story("D4", "F4")]
    #[test]
    fn 応答が_json_のオブジェクトでなければ_searcherror_を返す() {
        let (url, _) = serve("200 OK", "[1, 2]");
        let err = ask(&url, "Nat").expect_err("配列");
        assert!(err.to_string().contains("オブジェクトではない"), "{err}");
    }
}

mod docs_spec_md_との対応 {
    //! ja: docs/spec.md との対応
    //!
    //! docs/spec.md は、テストの doc の ja: の文から生成する (crates/spec)。
    //! 手で書き足す場所を作らない代わりに、生成し忘れをこのテストで検出する。
    use super::*;

    /// ja: テストとストーリーの ja: の文から、docs/spec.md と同じ内容を生成する
    #[story("X1")]
    #[test]
    fn テストとストーリーの_ja_の文から_docs_spec_md_と同じ内容を生成する() {
        if let Err(why) = spec::check(&spec::root()) {
            panic!("{why}");
        }
    }
}

mod 作業ツリーから作る知らせ {
    //! ja: 作業ツリーから作る知らせ
    //!
    //! crates/dev-checks が、開発の手順から外れたことを Claude Code の hook で AI に知らせる。
    //! 知らせは止めるためではなく、手順に戻ってもらうためのものである。
    use super::*;
    use dev_checks::{Notice, Tree, notices};

    fn tree(branch: &str, changed: &[&str]) -> Tree {
        Tree {
            branch: branch.to_string(),
            changed: changed.iter().map(|path| path.to_string()).collect(),
        }
    }

    /// ja: main-rs でコードとテストを変えた作業ツリーには、枝を切る知らせだけを返す
    #[story("X4")]
    #[test]
    fn main_rs_でコードとテストを変えた作業ツリーには_枝を切る知らせだけを返す() {
        let found = notices(&tree(
            "main-rs",
            &["crates/leani/src/repl.rs", "crates/leani/tests/parsing.rs"],
        ));
        assert_eq!(
            found,
            vec![Notice::OnBase {
                branch: "main-rs".to_string()
            }]
        );
    }

    /// ja: 枝でテストを変えずにコードを変えた作業ツリーには、テストを先に書く知らせを返す
    #[story("X4")]
    #[test]
    fn 枝でテストを変えずにコードを変えた作業ツリーには_テストを先に書く知らせを返す() {
        let found = notices(&tree("hooks", &["crates/leani-core/src/pure.rs"]));
        assert_eq!(found, vec![Notice::CodeWithoutTest]);
    }

    /// ja: 枝でコードとテストを変えた作業ツリーには、空の一覧を返す
    #[story("X4")]
    #[test]
    fn 枝でコードとテストを変えた作業ツリーには_空の一覧を返す() {
        let found = notices(&tree(
            "hooks",
            &["src/leani/kernel.py", "tests/test_kernel.py"],
        ));
        assert_eq!(found, vec![]);
    }

    /// ja: detached HEAD でファイルを変えた作業ツリーには、detached HEAD の上だという知らせを返す
    #[story("X4")]
    #[test]
    fn detached_head_でファイルを変えた作業ツリーには_detached_head_の上だという知らせを返す() {
        let found = notices(&tree("HEAD", &["docs/guide/proof.md"]));
        assert_eq!(
            found,
            vec![Notice::OnBase {
                branch: "detached HEAD".to_string()
            }]
        );
    }

    /// ja: 枝で crates/spec と crates/story の下のコードだけを変えた作業ツリーには、空の一覧を返す
    #[story("X4")]
    #[test]
    fn 枝で_crates_spec_と_crates_story_の下のコードだけを変えた作業ツリーには_空の一覧を返す() {
        // spec と story の単体テストは crate の中にあるので、パスからはテストを変えたかが
        // 分からない。
        let found = notices(&tree(
            "hooks",
            &["crates/spec/src/lib.rs", "crates/story/src/lib.rs"],
        ));
        assert_eq!(found, vec![]);
    }

    /// ja: docs/spec.md か crates/spec の下のファイルを変えた作業ツリーには true を返し、ほかのファイルだけを変えた作業ツリーには false を返す
    #[story("X4")]
    #[test]
    fn docs_spec_md_か_crates_spec_の下のファイルを変えた作業ツリーには_true_を返し_ほかのファイルだけを変えた作業ツリーには_false_を返す()
     {
        let checks = |changed: &[&str]| dev_checks::checks_spec(&tree("hooks", changed));
        assert!(checks(&["docs/spec.md"]));
        assert!(checks(&["crates/spec/src/lib.rs"]));
        assert!(!checks(&[
            "docs/guide/proof.md",
            "crates/leani/src/repl.rs"
        ]));
    }

    /// ja: main-rs で . で始まるファイルだけを変えた作業ツリーには、空の一覧を返す
    #[story("X4")]
    #[test]
    fn main_rs_で_で始まるファイルだけを変えた作業ツリーには_空の一覧を返す() {
        let found = notices(&tree("main-rs", &[".envrc", ".claude/settings.json"]));
        assert_eq!(found, vec![]);
    }
}

mod hook_への応答 {
    //! ja: hook への応答
    //!
    //! Claude Code が hook に渡す JSON を読み、知らせを JSON で返す。
    use super::*;
    use dev_checks::{Notice, input, reply};

    fn notices() -> Vec<Notice> {
        vec![
            Notice::CodeWithoutTest,
            Notice::OnBase {
                branch: "main-rs".to_string(),
            },
        ]
    }

    fn stop(active: bool) -> String {
        json!({"session_id": "s", "hook_event_name": "Stop", "stop_hook_active": active})
            .to_string()
    }

    /// ja: ファイルを変えた PostToolUse の入力には、そのファイルに関係する知らせだけを含む応答を返す
    #[story("X4")]
    #[test]
    fn ファイルを変えた_posttooluse_の入力には_そのファイルに関係する知らせだけを含む応答を返す() {
        let raw = json!({
            "session_id": "s",
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_input": {"file_path": "/repo/README.md"},
        })
        .to_string();
        let given = input(&raw, Path::new("/repo")).expect("input");
        let (out, _) = reply(&given.event, &notices(), &[]);
        let out: serde_json::Value = serde_json::from_str(&out.expect("reply")).expect("json");
        let context = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("additionalContext");
        assert!(context.contains("main-rs"), "{context}");
        assert!(
            !context.contains(&Notice::CodeWithoutTest.text()),
            "{context}"
        );
    }

    /// ja: Stop の入力には、知らせを理由にして止める応答を返す
    #[story("X4")]
    #[test]
    fn stop_の入力には_知らせを理由にして止める応答を返す() {
        let given = input(&stop(false), Path::new("/repo")).expect("input");
        let (out, _) = reply(&given.event, &notices(), &[]);
        let out: serde_json::Value = serde_json::from_str(&out.expect("reply")).expect("json");
        assert_eq!(out["decision"], "block");
        let reason = out["reason"].as_str().expect("reason");
        assert!(reason.contains(&Notice::CodeWithoutTest.text()), "{reason}");
        assert!(reason.contains("main-rs"), "{reason}");
    }

    /// ja: stop_hook_active が true の Stop の入力には、知らせがあっても None を返す
    #[story("X4")]
    #[test]
    fn stop_hook_active_が_true_の_stop_の入力には_知らせがあっても_none_を返す() {
        let given = input(&stop(true), Path::new("/repo")).expect("input");
        assert_eq!(reply(&given.event, &notices(), &[]), (None, vec![]));
    }

    /// ja: 同じセッションで一度返した知らせには、二度目に None を返す
    #[story("X4")]
    #[test]
    fn 同じセッションで一度返した知らせには_二度目に_none_を返す() {
        let given = input(&stop(false), Path::new("/repo")).expect("input");
        let (first, seen) = reply(&given.event, &notices(), &[]);
        assert!(first.is_some());
        assert_eq!(reply(&given.event, &notices(), &seen), (None, vec![]));
    }
}

mod diff_から集めるテストの文 {
    //! ja: diff から集めるテストの文
    //!
    //! スキル leani-test-text が、見直す文を集めるために使う。
    use super::*;

    /// ja: 足した ja: の行を、ファイルの名前と行の番号を付けて返す
    #[story("X4")]
    #[test]
    fn 足した_ja_の行を_ファイルの名前と行の番号を付けて返す() {
        let diff = "\
diff --git a/crates/leani/tests/parsing.rs b/crates/leani/tests/parsing.rs
--- a/crates/leani/tests/parsing.rs
+++ b/crates/leani/tests/parsing.rs
@@ -10,2 +10,3 @@ mod x {
-    /// ja: 古い文
+    /// ja: 新しい文
+    /// 説明の行
+    #[story(\"X4\")]
diff --git a/tests/test_kernel.py b/tests/test_kernel.py
--- a/tests/test_kernel.py
+++ b/tests/test_kernel.py
@@ -40,0 +41 @@ def describe_x():
+        ja: カーネルの文
";
        assert_eq!(
            dev_checks::added_texts(diff),
            vec![
                "crates/leani/tests/parsing.rs:10: ja: 新しい文",
                "tests/test_kernel.py:41: ja: カーネルの文",
            ]
        );
    }
}

mod main_rs_から足したテストの文 {
    //! ja: main-rs から足したテストの文
    //!
    //! `just test-texts` が、main-rs からの差分と、追跡していないテストのファイルから集める。
    use super::*;
    use dev_checks::test_texts;

    /// ja: 追跡していないテストのファイルにある ja: の行を、ファイルの名前と行の番号を付けて返す
    #[story("X5")]
    #[test]
    fn 追跡していないテストのファイルにある_ja_の行を_ファイルの名前と行の番号を付けて返す() {
        let dir = tmp();
        git(dir.path(), &["init", "-q", "-b", "main-rs"]);
        commit(dir.path(), &[("README.md", "x\n")], "docs: README");
        git(dir.path(), &["switch", "-q", "-c", "topic"]);
        let tests = dir.path().join("crates/leani/tests");
        fs::create_dir_all(&tests).expect("mkdir");
        fs::write(
            tests.join("new.rs"),
            "mod x {\n    /// ja: 新しい文\n    /// 説明の行\n}\n",
        )
        .expect("write");
        assert_eq!(
            test_texts(dir.path()).expect("test_texts"),
            vec!["crates/leani/tests/new.rs:2: ja: 新しい文"]
        );
    }

    /// ja: 日本語の名前のテストのファイルで足した ja: の行を、そのファイルの名前を付けて返す
    #[story("X5")]
    #[test]
    fn 日本語の名前のテストのファイルで足した_ja_の行を_そのファイルの名前を付けて返す() {
        let dir = tmp();
        git(dir.path(), &["init", "-q", "-b", "main-rs"]);
        commit(dir.path(), &[("README.md", "x\n")], "docs: README");
        git(dir.path(), &["switch", "-q", "-c", "topic"]);
        commit(
            dir.path(),
            &[(
                "crates/leani/tests/履歴.rs",
                "mod x {\n    /// ja: 足した文\n}\n",
            )],
            "test: 足す",
        );
        assert_eq!(
            test_texts(dir.path()).expect("test_texts"),
            vec!["crates/leani/tests/履歴.rs:2: ja: 足した文"]
        );
    }

    /// ja: 追跡していない UTF-8 でないファイルがテストのディレクトリにあっても、テストのファイルの ja: の行を返す
    #[story("X5")]
    #[test]
    fn 追跡していない_utf_8_でないファイルがテストのディレクトリにあっても_テストのファイルの_ja_の行を返す()
     {
        let dir = tmp();
        git(dir.path(), &["init", "-q", "-b", "main-rs"]);
        commit(dir.path(), &[("README.md", "x\n")], "docs: README");
        git(dir.path(), &["switch", "-q", "-c", "topic"]);
        let tests = dir.path().join("tests");
        fs::create_dir_all(&tests).expect("mkdir");
        fs::write(tests.join("image.png"), [0x89, 0x50, 0xff, 0xfe]).expect("write");
        fs::write(
            tests.join("test_new.py"),
            "def test_x():\n    \"\"\"\n    ja: 新しい文\n    \"\"\"\n",
        )
        .expect("write");
        assert_eq!(
            test_texts(dir.path()).expect("test_texts"),
            vec!["tests/test_new.py:3: ja: 新しい文"]
        );
    }
}

mod git_を動かす前に確かめる_リポジトリの_config {
    //! ja: git を動かす前に確かめる、リポジトリの config
    //!
    //! hook は sandbox の外で動くので、`.git/config` に書いたコマンドを git に実行させない。
    //! 動かしてよいキーを並べ、それ以外のキーがあれば git を動かさない。
    use super::*;
    use dev_checks::unknown_keys;

    /// `git config --list --show-scope --name-only -z` の出力の形にする。
    fn listed(entries: &[(&str, &str)]) -> String {
        entries
            .iter()
            .map(|(scope, key)| format!("{scope}\0{key}\0"))
            .collect()
    }

    /// ja: 既知のキーだけの config には、空の一覧を返す
    #[story("X4")]
    #[test]
    fn 既知のキーだけの_config_には_空の一覧を返す() {
        let list = listed(&[
            ("local", "core.repositoryformatversion"),
            ("local", "core.filemode"),
            ("local", "user.name"),
            ("local", "remote.origin.url"),
            ("local", "remote.origin.fetch"),
            ("local", "branch.main-rs.remote"),
            ("local", "branch.main-rs.merge"),
        ]);
        assert_eq!(unknown_keys(&list), Vec::<String>::new());
    }

    /// ja: local と global に filter のキーがある config には、local のキーだけを返す
    #[story("X4")]
    #[test]
    fn local_と_global_に_filter_のキーがある_config_には_local_のキーだけを返す() {
        let list = listed(&[
            ("global", "filter.lfs.clean"),
            ("local", "core.bare"),
            ("local", "filter.x.clean"),
            ("worktree", "core.fsmonitor"),
        ]);
        assert_eq!(
            unknown_keys(&list),
            vec!["filter.x.clean".to_string(), "core.fsmonitor".to_string()]
        );
    }

    /// ja: subsection の名前に = があるキーを含む config には、そのキーの全体を返す
    #[story("X4")]
    #[test]
    fn subsection_の名前に_があるキーを含む_config_には_そのキーの全体を返す() {
        let list = listed(&[("local", "remote.a.url=b.uploadpack")]);
        assert_eq!(
            unknown_keys(&list),
            vec!["remote.a.url=b.uploadpack".to_string()]
        );
    }
}

mod 枝を切る前の確認 {
    //! ja: 枝を切る前の確認
    //!
    //! `just start` が、`git switch -c` の前に `dev-checks can-start` で確かめる。
    //! 引数は今の枝の名前である。
    use super::*;
    use dev_checks::can_start;

    /// ja: main-rs には Ok を返す
    #[story("X5")]
    #[test]
    fn main_rs_には_ok_を返す() {
        assert_eq!(can_start("main-rs"), Ok(()));
    }

    /// ja: main には、git switch main-rs を案内するエラーを返す
    #[story("X5")]
    #[test]
    fn main_には_git_switch_main_rs_を案内するエラーを返す() {
        let err = can_start("main").expect_err("main");
        assert!(err.contains("git switch main-rs"), "{err}");
    }

    /// ja: main-rs と main のほかの枝には、その枝の名前を含むエラーを返す
    #[story("X5")]
    #[test]
    fn main_rs_と_main_のほかの枝には_その枝の名前を含むエラーを返す() {
        let err = can_start("hooks").expect_err("hooks");
        assert!(err.contains("hooks"), "{err}");
    }

    /// ja: detached HEAD を表す空の名前と HEAD には、エラーを返す
    #[story("X5")]
    #[test]
    fn detached_head_を表す空の名前と_head_には_エラーを返す() {
        assert!(can_start("").is_err());
        assert!(can_start("HEAD").is_err());
    }
}

mod merge_する前の確認 {
    //! ja: merge する前の確認
    //!
    //! `just finish` が、`just check` の前と後に `dev-checks can-finish` で確かめる。
    //! 後では、`just check` の前に記録した commit を渡し、途中で commit が増えていないことを確かめる。
    use super::*;
    use dev_checks::{Finish, can_finish};

    /// merge してよい状態。
    fn ready() -> Finish {
        Finish {
            branch: "hooks".to_string(),
            dirty: vec![],
            untracked: vec![],
            base_is_ancestor: true,
            recorded: Some("abc".to_string()),
            head: "abc".to_string(),
        }
    }

    /// ja: 枝の上で、変更が無く、main-rs が HEAD の祖先で、HEAD が記録した commit と同じときは Ok を返す
    #[story("X5")]
    #[test]
    fn 枝の上で_変更が無く_main_rs_が_head_の祖先で_head_が記録した_commit_と同じときは_ok_を返す()
    {
        assert_eq!(can_finish(&ready()), Ok(()));
    }

    /// ja: detached HEAD ではエラーを返す
    #[story("X5")]
    #[test]
    fn detached_head_ではエラーを返す() {
        let given = Finish {
            branch: String::new(),
            ..ready()
        };
        assert!(can_finish(&given).is_err());
    }

    /// ja: main-rs と main の上では、その枝の名前を含むエラーを返す
    #[story("X5")]
    #[test]
    fn main_rs_と_main_の上では_その枝の名前を含むエラーを返す() {
        ["main-rs", "main"].iter().for_each(|branch| {
            let given = Finish {
                branch: branch.to_string(),
                ..ready()
            };
            let err = can_finish(&given).expect_err("base");
            assert!(err.contains(branch), "{err}");
        });
    }

    /// ja: 追跡しているファイルに commit していない変更があるときは、そのファイルの名前を含むエラーを返す
    #[story("X5")]
    #[test]
    fn 追跡しているファイルに_commit_していない変更があるときは_そのファイルの名前を含むエラーを返す()
     {
        let given = Finish {
            dirty: vec!["justfile".to_string()],
            ..ready()
        };
        let err = can_finish(&given).expect_err("dirty");
        assert!(err.contains("justfile"), "{err}");
    }

    /// ja: 追跡していないファイルがあるときは、そのファイルの名前を含むエラーを返す
    #[story("X5")]
    #[test]
    fn 追跡していないファイルがあるときは_そのファイルの名前を含むエラーを返す() {
        let given = Finish {
            untracked: vec!["new.rs".to_string()],
            ..ready()
        };
        let err = can_finish(&given).expect_err("untracked");
        assert!(err.contains("new.rs"), "{err}");
    }

    /// ja: main-rs が HEAD の祖先でないときは、git rebase main-rs を案内するエラーを返す
    #[story("X5")]
    #[test]
    fn main_rs_が_head_の祖先でないときは_git_rebase_main_rs_を案内するエラーを返す() {
        let given = Finish {
            base_is_ancestor: false,
            ..ready()
        };
        let err = can_finish(&given).expect_err("ancestor");
        assert!(err.contains("git rebase main-rs"), "{err}");
    }

    /// ja: HEAD が記録した commit と違うときは、エラーを返す
    #[story("X5")]
    #[test]
    fn head_が記録した_commit_と違うときは_エラーを返す() {
        let given = Finish {
            head: "def".to_string(),
            ..ready()
        };
        assert!(can_finish(&given).is_err());
    }

    /// ja: 記録した commit が無いときは、HEAD を比べずに Ok を返す
    #[story("X5")]
    #[test]
    fn 記録した_commit_が無いときは_head_を比べずに_ok_を返す() {
        let given = Finish {
            recorded: None,
            head: "def".to_string(),
            ..ready()
        };
        assert_eq!(can_finish(&given), Ok(()));
    }
}

mod commit_の件名の確認 {
    //! ja: commit の件名の確認
    //!
    //! `dev-checks can-finish` が、main-rs から足した commit のメッセージ
    //! (`git log --format=%x00%B`) を読み、1 行目の件名を確かめる。
    use super::*;
    use dev_checks::bad_subjects;

    /// `git log --format=%x00%B` の出力の形にする。
    fn log(messages: &[&str]) -> String {
        messages.iter().map(|m| format!("\0{m}\n")).collect()
    }

    /// ja: feat: のような型で始まらない件名と、日本語の文字を含まない件名を、元の順に返す
    #[story("X5")]
    #[test]
    fn feat_のような型で始まらない件名と_日本語の文字を含まない件名を_元の順に返す() {
        let log = log(&[
            "feat: 枝を切る",
            "fix: typo",
            "枝を切る",
            "docs(spec): 文書を直す",
            "chore: 整形する\n\n本文",
        ]);
        assert_eq!(
            bad_subjects(&log),
            vec!["fix: typo", "枝を切る", "docs(spec): 文書を直す"]
        );
    }

    /// ja: 空のメッセージには件名が無いという文を返し、2 行目にだけ日本語の文字があるメッセージには 1 行目を返す
    #[story("X5")]
    #[test]
    fn 空のメッセージには件名が無いという文を返し_2_行目にだけ日本語の文字があるメッセージには_1_行目を返す()
     {
        let log = log(&["", "fix: typo\n直す"]);
        assert_eq!(bad_subjects(&log), vec!["(件名が無い)", "fix: typo"]);
    }

    /// ja: commit が無い出力には、空の一覧を返す
    #[story("X5")]
    #[test]
    fn commit_が無い出力には_空の一覧を返す() {
        assert_eq!(bad_subjects(""), Vec::<String>::new());
    }
}

mod merge_のあとの案内 {
    //! ja: merge のあとの案内
    //!
    //! hook はインストールした dev-checks で動くので、hook のコードを変えて merge したら、
    //! ユーザーにインストールし直してもらう。引数は、merge で変わったファイルである。
    use super::*;
    use dev_checks::reinstall;

    /// ja: crates/dev-checks か crates/spec の下のファイルか、Cargo.toml か、Cargo.lock を変えたときは、cargo install --path crates/dev-checks を頼む文を返す
    #[story("X5")]
    #[test]
    fn crates_dev_checks_か_crates_spec_の下のファイルか_cargo_toml_か_cargo_lock_を変えたときは_cargo_install_path_crates_dev_checks_を頼む文を返す()
     {
        [
            "crates/dev-checks/src/lib.rs",
            "crates/spec/src/lib.rs",
            "Cargo.toml",
            "Cargo.lock",
        ]
        .iter()
        .for_each(|path| {
            let text = reinstall(&["README.md".to_string(), path.to_string()]).expect(path);
            assert!(
                text.contains("cargo install --path crates/dev-checks"),
                "{text}"
            );
        });
    }

    /// ja: ほかのファイルだけを変えたときは None を返す
    #[story("X5")]
    #[test]
    fn ほかのファイルだけを変えたときは_none_を返す() {
        let changed = [
            "crates/leani/src/repl.rs".to_string(),
            "crates/spec-x/Cargo.toml".to_string(),
        ];
        assert_eq!(reinstall(&changed), None);
    }
}

mod テストの文の判断の確認 {
    //! ja: テストの文の判断の確認
    //!
    //! スキル leani-test-text では、AI が `just test-texts` の文ごとの判断を
    //! `target/dev-checks/test-texts.json` に書き、`just test-texts-check` が確かめる。
    //! 引数は、その場で集め直した文 (`ファイル:行: 文` の行) と、test-texts.json の中身である。
    use super::*;
    use dev_checks::check_test_texts;

    fn current() -> Vec<String> {
        vec![
            "crates/leani/tests/parsing.rs:10: ja: 文を返す".to_string(),
            "crates/leani/tests/parsing.rs:11: ja: 別の文を返す".to_string(),
        ]
    }

    fn ok(place: &str, text: &str) -> serde_json::Value {
        json!({"place": place, "text": text, "verdict": "ok"})
    }

    /// fixed は、text と同じ `ja:` で始める。
    fn ng(place: &str, text: &str) -> serde_json::Value {
        let fixed = format!("{} 直した文", &text[..3]);
        json!({"place": place, "text": text, "verdict": "ng", "reason": "結果が無い", "fixed": fixed})
    }

    /// ja: 今の文を 1 つずつ持つ答えには、ng の文の一覧を返し、関数名か mod の名前も変えることを添える
    #[story("X5")]
    #[test]
    fn 今の文を_1_つずつ持つ答えには_ng_の文の一覧を返し_関数名か_mod_の名前も変えることを添える() {
        let answer = json!([
            ok("crates/leani/tests/parsing.rs:10", "ja: 文を返す"),
            ng("crates/leani/tests/parsing.rs:11", "ja: 別の文を返す"),
        ]);
        let found = check_test_texts(&current(), &answer.to_string()).expect("verify");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("parsing.rs:11"), "{found:?}");
        assert!(found[0].contains("直した文"), "{found:?}");
        assert!(
            found[0].contains("関数名か mod の名前も変える"),
            "{found:?}"
        );
    }

    /// ja: 今の文が抜けた答えには、抜けた文の場所を含むエラーを返す
    #[story("X5")]
    #[test]
    fn 今の文が抜けた答えには_抜けた文の場所を含むエラーを返す() {
        let answer = json!([ok("crates/leani/tests/parsing.rs:10", "ja: 文を返す")]);
        let err = check_test_texts(&current(), &answer.to_string()).expect_err("missing");
        assert!(err.contains("parsing.rs:11"), "{err}");
    }

    /// ja: 同じ文を 2 回持つ答えには、その文の場所を含むエラーを返す
    #[story("X5")]
    #[test]
    fn 同じ文を_2_回持つ答えには_その文の場所を含むエラーを返す() {
        let answer = json!([
            ok("crates/leani/tests/parsing.rs:10", "ja: 文を返す"),
            ok("crates/leani/tests/parsing.rs:10", "ja: 文を返す"),
            ok("crates/leani/tests/parsing.rs:11", "ja: 別の文を返す"),
        ]);
        let err = check_test_texts(&current(), &answer.to_string()).expect_err("twice");
        assert!(err.contains("parsing.rs:10"), "{err}");
    }

    /// ja: 今の文と text が違う答えには、その場所を含むエラーを返す
    #[story("X5")]
    #[test]
    fn 今の文と_text_が違う答えには_その場所を含むエラーを返す() {
        let answer = json!([
            ok("crates/leani/tests/parsing.rs:10", "ja: 古い文"),
            ok("crates/leani/tests/parsing.rs:11", "ja: 別の文を返す"),
        ]);
        let err = check_test_texts(&current(), &answer.to_string()).expect_err("stale");
        assert!(err.contains("parsing.rs:10"), "{err}");
    }

    /// ja: verdict が ok と ng のどちらでもない答えと、ng に reason か fixed が無い答えと、ok に reason がある答えには、エラーを返す
    #[story("X5")]
    #[test]
    fn verdict_が_ok_と_ng_のどちらでもない答えと_ng_に_reason_か_fixed_が無い答えと_ok_に_reason_がある答えには_エラーを返す()
     {
        let second = ok("crates/leani/tests/parsing.rs:11", "ja: 別の文を返す");
        let place = "crates/leani/tests/parsing.rs:10";
        let text = "ja: 文を返す";
        [
            json!({"place": place, "text": text, "verdict": "maybe"}),
            json!({"place": place, "text": text, "verdict": "ng", "reason": "結果が無い"}),
            json!({"place": place, "text": text, "verdict": "ng", "fixed": "直した文"}),
            json!({"place": place, "text": text, "verdict": "ok", "reason": "結果が無い"}),
        ]
        .into_iter()
        .for_each(|first| {
            let answer = json!([first, second]);
            assert!(
                check_test_texts(&current(), &answer.to_string()).is_err(),
                "{answer}"
            );
        });
        assert!(check_test_texts(&current(), "{}").is_err());
    }

    /// ja: ng の fixed が、元の文と同じ ja: で始まらない答えと、その後ろに文が無い答えと、元の文と同じ答えには、その場所を含むエラーを返す
    #[story("X5")]
    #[test]
    fn ng_の_fixed_が_元の文と同じ_ja_で始まらない答えと_その後ろに文が無い答えと_元の文と同じ答えには_その場所を含むエラーを返す()
     {
        let second = ok("crates/leani/tests/parsing.rs:11", "ja: 別の文を返す");
        let place = "crates/leani/tests/parsing.rs:10";
        let text = "ja: 文を返す";
        ["en: 直した文", "直した文", "ja:  ", "ja: 文を返す"]
            .into_iter()
            .for_each(|fixed| {
                let first = json!({"place": place, "text": text, "verdict": "ng", "reason": "結果が無い", "fixed": fixed});
                let answer = json!([first, second]);
                let err = check_test_texts(&current(), &answer.to_string()).expect_err(fixed);
                assert!(err.contains("parsing.rs:10"), "{fixed}: {err}");
            });
    }
}

mod vendor_yomiyasu_source_から読む版 {
    //! ja: vendor/yomiyasu/SOURCE から読む版
    //!
    //! `just yomiyasu-update` は、取り込んだ yomiyasu の ref と commit を SOURCE に書く。
    use super::*;
    use dev_checks::lint_version;

    /// ja: ref と commit の行があれば、ref と commit の先頭の 7 文字を返す
    #[story("X5")]
    #[test]
    fn ref_と_commit_の行があれば_ref_と_commit_の先頭の_7_文字を返す() {
        let raw = "repo=https://github.com/nanaism/yomiyasu\nref=v2.5.0\ncommit=29d67ccb05e370b5958d72920a9cd1aa829dee80\n";
        assert_eq!(lint_version(raw), Some("v2.5.0 (29d67cc)".to_string()));
    }

    /// ja: commit の行が無ければ None を返す
    #[story("X5")]
    #[test]
    fn commit_の行が無ければ_none_を返す() {
        assert_eq!(lint_version("ref=v2.5.0\n"), None);
    }
}

mod vendor_に置いた_yomiyasu_の_lint {
    //! ja: vendor に置いた yomiyasu の lint
    //!
    //! `just yomiyasu-update` で版を入れ替えたあとも、`just lint-ja` が出力を読めることを確かめる。
    use super::*;
    use dev_checks::{find_lint, lint_file};

    /// ja: 日本語のファイルにかけると、規則と行の付いた指摘を返す
    #[story("X5")]
    #[test]
    fn 日本語のファイルにかけると_規則と行の付いた指摘を返す() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = tmp();
        let file = dir.path().join("a.md");
        fs::write(
            &file,
            "# 手順\n\nleani は REPL ではなく、証明を書く道具だ。\n",
        )
        .expect("write");
        let (script, _) = find_lint(&root).expect("find_lint");
        let found = lint_file(&root, &script, &file).expect("lint_file");
        assert!(
            found
                .iter()
                .any(|f| f.rule == "negative_parallelism" && f.line == 3),
            "{found:?}"
        );
    }
}

mod yomiyasu_の_lint_の出力から残す指摘 {
    //! ja: yomiyasu の lint の出力から残す指摘
    //!
    //! docs/development.md の「文書の書き方」と食い違う規則の指摘を外す。引数は `--json` の出力である。
    use super::*;
    use dev_checks::{Finding, kept_findings};

    fn finding(rule: &str, line: u64) -> serde_json::Value {
        json!({"rule": rule, "line": line, "severity": "warn", "message": format!("{rule} の指摘"), "snippet": "s"})
    }

    fn expected() -> Vec<Finding> {
        vec![Finding {
            line: 5,
            rule: "negative_parallelism".to_string(),
            message: "negative_parallelism の指摘".to_string(),
        }]
    }

    /// ja: 箇条書きの比率の指摘を外して返す
    #[story("X5")]
    #[test]
    fn 箇条書きの比率の指摘を外して返す() {
        let raw = json!({
            "format": "yomiyasu-lint",
            "format_version": 2,
            "tool_version": "2.5.0",
            "findings": [finding("excess_list", 1), finding("negative_parallelism", 5)],
            "candidate_count": 2,
        });
        assert_eq!(kept_findings(&raw.to_string()), Ok(expected()));
    }
}

mod lake_プロジェクトの判定 {
    //! ja: Lake プロジェクトの判定
    //!
    //! 設定に環境が無いとき、カレントディレクトリから Lake プロジェクトを探す。
    use super::*;

    fn libs(dir: &Path, file: &str, text: &str) -> Vec<String> {
        fs::write(dir.join(file), text).expect("write");
        config::lake_libs(&path_str(dir))
    }

    /// ja: サブディレクトリから探すと、lakefile のある親ディレクトリを返す
    #[story("G6")]
    #[test]
    fn サブディレクトリから探すと_lakefile_のある親ディレクトリを返す() {
        let dir = tmp();
        fs::write(dir.path().join("lakefile.toml"), "").expect("write");
        let sub = dir.path().join("A").join("B");
        fs::create_dir_all(&sub).expect("mkdir");
        assert_eq!(
            config::lake_root(&path_str(&sub)),
            Some(path_str(dir.path()))
        );
    }

    /// ja: lakefile が無ければ None を返す
    #[story("G3", "G6")]
    #[test]
    fn lakefile_が無ければ_none_を返す() {
        let dir = tmp();
        assert_eq!(config::lake_root(&path_str(dir.path())), None);
    }

    /// ja: defaultTargets の無い lakefile.toml からは、すべての lean_lib の名前を返す
    #[story("G6")]
    #[test]
    fn defaulttargets_の無い_lakefile_toml_からは_すべての_lean_lib_の名前を返す() {
        let dir = tmp();
        let text = "name = \"p\"\n[[lean_lib]]\nname = \"Foo\"\n[[lean_lib]]\nname = \"Bar\"\n";
        assert_eq!(libs(dir.path(), "lakefile.toml", text), ["Foo", "Bar"]);
    }

    /// ja: default_target の無い lakefile.lean からは、すべての lean_lib の名前を返す
    #[story("G6")]
    #[test]
    fn default_target_の無い_lakefile_lean_からは_すべての_lean_lib_の名前を返す() {
        let dir = tmp();
        let text = "import Lake\nopen Lake DSL\n\nlean_lib Foo where\nlean_lib «Bar.Baz»\n";
        assert_eq!(libs(dir.path(), "lakefile.lean", text), ["Foo", "Bar.Baz"]);
    }

    /// ja: lakefile.toml からは、defaultTargets にある lean_lib の名前だけを返す
    #[story("G6")]
    #[test]
    fn lakefile_toml_からは_defaulttargets_にある_lean_lib_の名前だけを返す() {
        let dir = tmp();
        let text = "name = \"p\"\ndefaultTargets = [\"Foo\"]\n\
                    [[lean_lib]]\nname = \"Foo\"\n\
                    [[lean_lib]]\nname = \"Tests\"\nglobs = [\"Tests.+\"]\n";
        assert_eq!(libs(dir.path(), "lakefile.toml", text), ["Foo"]);
    }

    /// ja: lakefile.lean からは、同じ行か前の行に @[default_target] を付けた lean_lib の名前だけを返す
    #[story("G6")]
    #[test]
    fn lakefile_lean_からは_同じ行か前の行に_default_target_を付けた_lean_lib_の名前だけを返す() {
        let dir = tmp();
        let text = "import Lake\nopen Lake DSL\n\n\
                    @[default_target] lean_lib Foo where\n\
                    @[default_target]\nlean_lib «Bar.Baz»\n\
                    lean_lib Tests where\n  globs := #[.submodules `Tests]\n";
        assert_eq!(libs(dir.path(), "lakefile.lean", text), ["Foo", "Bar.Baz"]);
    }

    /// ja: default target が lean_exe だけの lakefile からは、すべての lean_lib の名前を返す
    #[story("G6")]
    #[test]
    fn default_target_が_lean_exe_だけの_lakefile_からは_すべての_lean_lib_の名前を返す() {
        let dir = tmp();
        // lake new のひな形。exe が lib を import するので、lib もビルドされる。
        let toml = "name = \"foo\"\ndefaultTargets = [\"foo\"]\n\
                    [[lean_lib]]\nname = \"Foo\"\n\
                    [[lean_exe]]\nname = \"foo\"\nroot = \"Main\"\n";
        let lean = "import Lake\nopen Lake DSL\n\n\
                    lean_lib Foo where\n\n\
                    @[default_target]\nlean_exe foo where\n  root := `Main\n";
        assert_eq!(
            (
                libs(dir.path(), "lakefile.toml", toml),
                libs(tmp().path(), "lakefile.lean", lean)
            ),
            (vec!["Foo".to_string()], vec!["Foo".to_string()])
        );
    }

    /// ja: TOML として読めない lakefile.toml からは、空を返す
    #[story("G4", "G6")]
    #[test]
    fn toml_として読めない_lakefile_toml_からは_空を返す() {
        let dir = tmp();
        assert!(libs(dir.path(), "lakefile.toml", "[[lean_lib]\n").is_empty());
    }

    /// ja: 設定が無ければ、上にある Lake プロジェクトのディレクトリ名と lean_lib で環境を作る
    #[story("G6")]
    #[test]
    fn 設定が無ければ_上にある_lake_プロジェクトのディレクトリ名と_lean_lib_で環境を作る() {
        let dir = tmp();
        let proj = dir.path().join("myproj");
        fs::create_dir_all(proj.join("sub")).expect("mkdir");
        fs::write(
            proj.join("lakefile.toml"),
            "[[lean_lib]]\nname = \"MyProj\"\n",
        )
        .expect("write");
        let ctx = ctx_at(&path_str(&proj.join("sub")));
        let got = config::resolve(&ctx, None, None, &[], &table("")).expect("resolve");
        assert_eq!(
            (got.name.as_str(), got.project, got.imports),
            ("myproj", Some(path_str(&proj)), vec!["MyProj".to_string()])
        );
    }

    /// ja: -p のパスの書き方によらず、プロジェクトのディレクトリ名を環境の名前にする
    #[story("G6")]
    #[test]
    fn p_のパスの書き方によらず_プロジェクトのディレクトリ名を環境の名前にする() {
        let dir = tmp();
        let proj = dir.path().join("myproj");
        fs::create_dir_all(dir.path().join("other")).expect("mkdir");
        fs::create_dir_all(&proj).expect("mkdir");
        fs::write(
            proj.join("lakefile.toml"),
            "[[lean_lib]]\nname = \"MyProj\"\n",
        )
        .expect("write");
        let home = path_str(dir.path());
        let cases = [
            ("../myproj/", path_str(&dir.path().join("other"))),
            (".", path_str(&proj)),
            ("~/myproj", "/".to_string()),
        ];
        for (arg, cwd) in cases {
            let ctx = ctx_with(&[("HOME", &home)], &cwd);
            let got = config::resolve(&ctx, None, Some(arg), &[], &table("")).expect("resolve");
            assert_eq!(
                (got.name.as_str(), got.project, got.imports),
                ("myproj", Some(path_str(&proj)), vec!["MyProj".to_string()]),
                "-p {arg}"
            );
        }
    }

    /// ja: Lake プロジェクトの外では、プロジェクトの無い plain という環境にする
    #[story("G3", "G6")]
    #[test]
    fn lake_プロジェクトの外では_プロジェクトの無い_plain_という環境にする() {
        let dir = tmp();
        let ctx = ctx_at(&path_str(dir.path()));
        let got = config::resolve(&ctx, None, None, &[], &table("")).expect("resolve");
        assert_eq!((got.name.as_str(), got.project), ("plain", None));
    }

    /// ja: import を指定すれば、lean_lib の代わりにそれを使う
    #[story("G6")]
    #[test]
    fn import_を指定すれば_lean_lib_の代わりにそれを使う() {
        let dir = tmp();
        fs::write(
            dir.path().join("lakefile.toml"),
            "[[lean_lib]]\nname = \"Mine\"\n",
        )
        .expect("write");
        let ctx = ctx_at(&path_str(dir.path()));
        let imports = ["Std".to_string()];
        let got = config::resolve(&ctx, None, None, &imports, &table("")).expect("resolve");
        assert_eq!(got.imports, ["Std"]);
    }
}

mod 起動オプション {
    //! ja: 起動オプション
    use super::*;

    fn parse(argv: &[&str]) -> Args {
        parse_args(argv).expect("parse_args")
    }

    /// ja: -i と --import を繰り返すと、すべての import を順に返す
    #[story("G6")]
    #[test]
    fn i_と_import_を繰り返すと_すべての_import_を順に返す() {
        assert_eq!(parse(&["-i", "A", "--import", "B"]).imports, ["A", "B"]);
    }

    /// ja: -e か --env の値を環境の名前として返す
    #[story("G5")]
    #[test]
    fn e_か_env_の値を環境の名前として返す() {
        assert_eq!(parse(&["-e", "m"]).name.as_deref(), Some("m"));
        assert_eq!(parse(&["--env", "m"]).name.as_deref(), Some("m"));
    }

    /// ja: 値の無い -e、-i、-p には、オプションの名前を含むエラーを返す
    #[story("G5", "G6")]
    #[test]
    fn 値の無い_e_i_p_には_オプションの名前を含むエラーを返す() {
        // 終了コードは bin が決める。ここではメッセージだけを確かめる。
        for flag in ["-e", "-i", "-p"] {
            let why = parse_args(&[flag]).expect_err("エラーにならない");
            assert!(why.contains(&format!("{flag} には")), "{why}");
        }
    }

    /// ja: 不明なオプションには、そのオプションを不明と書いたエラーを返す
    #[story("H1")]
    #[test]
    fn 不明なオプションには_そのオプションを不明と書いたエラーを返す() {
        let why = parse_args(&["--nosuch"]).expect_err("エラーにならない");
        assert!(why.contains("不明なオプション: --nosuch"), "{why}");
    }

    /// ja: ファイル名を、読み込むファイルとして返す
    #[story("B4")]
    #[test]
    fn ファイル名を_読み込むファイルとして返す() {
        assert_eq!(parse(&["foo.lean"]).preload.as_deref(), Some("foo.lean"));
    }

    /// ja: ファイルを 2 つ指定すると、1 つだけと書いたエラーを返す
    #[story("B4")]
    #[test]
    fn ファイルを_2_つ指定すると_1_つだけと書いたエラーを返す() {
        // 後のファイルだけを読み込むと、前のファイルを読み込んでいないことに気づけない。
        let why = parse_args(&["a.lean", "b.lean"]).expect_err("エラーにならない");
        assert!(why.contains("ファイルは 1 つだけ"), "{why}");
    }
}

mod 起動 {
    //! ja: 起動
    //!
    //! cli::main。`leani` コマンドを起動して、終了コードと表示を確かめる。エンジンの
    //! 用意は、偽の elan、lake、git を PATH に置いて差し替える。
    use super::*;
    use std::process::{Command, Stdio};

    /// コマンドの終了コードと、stdout と stderr の表示。
    struct Ran {
        code: i32,
        out: String,
        err: String,
    }

    /// input を stdin に渡してコマンドを動かし、終わるまで待つ。
    fn run(cmd: &mut Command, input: &str) -> Ran {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("write stdin");
        drop(stdin);
        let got = child.wait_with_output().expect("wait");
        Ran {
            code: got.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&got.stdout).into_owned(),
            err: String::from_utf8_lossy(&got.stderr).into_owned(),
        }
    }

    /// 環境変数を vars だけにした `leani`。設定、履歴、state は dir の下に向け、init は
    /// 使わない。
    fn isolated(dir: &Path, vars: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_leani"));
        cmd.env_clear()
            .env("HOME", dir)
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("LEANI_CONFIG", dir.join("config.toml"))
            .env("LEANI_HISTORY", dir.join("history"))
            .env("LEANI_INIT", "")
            .envs(vars.iter().copied())
            .current_dir(dir);
        cmd
    }

    /// 本物のエンジンを使う `leani`。PATH と HOME はプロセスのものを使い、設定、
    /// 履歴だけを dir の下に向け、init は使わない (engine.rs の sandbox と同じ)。
    fn real(dir: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_leani"));
        cmd.env("LEANI_CONFIG", dir.join("config.toml"))
            .env("LEANI_HISTORY", dir.join("history"))
            .env("LEANI_INIT", "")
            .env_remove("LEANI_ENGINE")
            .env_remove("LEANI_NO_SETUP")
            .current_dir(dir);
        cmd
    }

    /// 設定ファイルを dir に書き、そのパスを返す。
    fn config(dir: &Path, text: &str) -> String {
        let path = dir.join("config.toml");
        fs::write(&path, text).expect("write config");
        path_str(&path)
    }

    fn with_engine(eng: &str) -> String {
        format!("default = \"t\"\n[env.t]\nimports = []\nengine = \"{eng}\"\n")
    }

    const NO_ENGINE: &str = "default = \"t\"\n[env.t]\nimports = []\n";

    /// ja: エンジンが用意済みなら、leani --setup を実行すると用意せずに用意済みと表示する
    #[story("G3")]
    #[test]
    fn エンジンが用意済みなら_leani_setup_を実行すると用意せずに用意済みと表示する() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v1");
        config(dir.path(), &with_engine(&eng));
        let git = fake_git(&dir.path().join("git.log"), &[]);
        let path = fake_tools(dir.path(), &[("elan", ""), ("lake", ""), ("git", &git)]);

        let got = run(isolated(dir.path(), &[("PATH", &path)]).arg("--setup"), "");

        assert_eq!(got.code, 0, "{}", got.err);
        assert!(got.out.contains("用意済み"), "{}", got.out);
        assert_eq!(git_log(dir.path()), "", "エンジンを用意してしまった");
    }

    /// ja: エンジンが無ければ、LEANI_NO_SETUP があっても leani --setup でエンジンを用意する
    #[story("G3")]
    #[test]
    fn エンジンが無ければ_leani_no_setup_があっても_leani_setup_でエンジンを用意する() {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let git = fake_git(&dir.path().join("git.log"), &["v4.1.0"]);
        let lake = fake_lake(&dir.path().join("lake.count"));
        let lean = "echo 'Lean (version 4.1.0, arm64-apple-darwin, commit 0, Release)'";
        let path = fake_tools(
            dir.path(),
            &[("elan", ""), ("git", &git), ("lake", &lake), ("lean", lean)],
        );

        // --setup で明示的に頼まれたときは、LEANI_NO_SETUP があっても用意する。
        let vars = [("PATH", path.as_str()), ("LEANI_NO_SETUP", "1")];
        let got = run(isolated(dir.path(), &vars).arg("--setup"), "");

        assert_eq!(got.code, 0, "{}", got.err);
        assert!(
            git_log(dir.path()).contains("clone"),
            "エンジンを用意していない"
        );
        let repl = dir
            .path()
            .join("state/leani/engine/v4.1.0/.lake/build/bin/repl");
        assert!(repl.is_file(), "repl が無い: {}", repl.display());
    }

    /// ja: lean-toolchain のあるディレクトリでプロジェクトの無い環境の leani --setup を実行すると、elan の既定のバージョンでエンジンを用意する
    #[story("G3")]
    #[test]
    fn lean_toolchain_のあるディレクトリでプロジェクトの無い環境の_leani_setup_を実行すると_elan_の既定のバージョンでエンジンを用意する()
     {
        // 別の Lean プロジェクトの中で起動したとき。lean はカレントディレクトリの
        // lean-toolchain を見てバージョンを決める。
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        fs::write(
            dir.path().join("lean-toolchain"),
            "leanprover/lean4:v4.2.0\n",
        )
        .expect("write");
        let git = fake_git(&dir.path().join("git.log"), &["v4.1.0", "v4.2.0"]);
        let lake = fake_lake(&dir.path().join("lake.count"));
        let lean = "if [ -f lean-toolchain ]; then v=4.2.0; else v=4.1.0; fi\n\
                    echo \"Lean (version $v, arm64-apple-darwin, commit 0, Release)\"";
        let path = fake_tools(
            dir.path(),
            &[("elan", ""), ("git", &git), ("lake", &lake), ("lean", lean)],
        );

        let got = run(isolated(dir.path(), &[("PATH", &path)]).arg("--setup"), "");

        assert_eq!(got.code, 0, "{}", got.err);
        let engines = dir.path().join("state/leani/engine");
        assert!(engines.join("v4.1.0").is_dir(), "{}", got.out);
        assert!(!engines.join("v4.2.0").exists(), "{}", got.out);
    }

    /// ja: leani を実行してエンジンが起動しなければ、起動しなかったと表示して exit 1 で終わる
    #[story("G4")]
    #[test]
    fn leani_を実行してエンジンが起動しなければ_起動しなかったと表示して_exit_1_で終わる() {
        let dir = tmp();
        let eng = built_engine(dir.path(), "leanprover/lean4:v1");
        config(dir.path(), &with_engine(&eng));
        // elan がすぐ終了するので、エンジンは最初の応答を返さずに終了する。
        let path = fake_tools(dir.path(), &[("elan", "exit 1"), ("lake", "")]);

        let got = run(&mut isolated(dir.path(), &[("PATH", &path)]), "");

        assert_eq!(got.code, 1, "{}", got.out);
        assert!(got.err.contains("エンジンが起動しなかった"), "{}", got.err);
    }

    /// ja: ELAN_TOOLCHAIN と LEAN_PATH を設定したシェルからプロジェクトの環境で leani を実行すると、2 つの環境変数を外して lake env を実行する
    #[story("G6")]
    #[test]
    fn elan_toolchain_と_lean_path_を設定したシェルからプロジェクトの環境で_leani_を実行すると_2_つの環境変数を外して_lake_env_を実行する()
     {
        // 別のプロジェクトの lake env の中から起動したとき。ELAN_TOOLCHAIN が残ると、
        // lake がプロジェクトの lean-toolchain と違う toolchain で動き、leani がその結果を
        // キャッシュする。
        let dir = tmp();
        let tc = "leanprover/lean4:v1";
        let eng = built_engine(dir.path(), tc);
        let proj = dir.path().join("proj");
        fs::create_dir(&proj).expect("mkdir");
        fs::write(proj.join("lean-toolchain"), format!("{tc}\n")).expect("write");
        fs::write(proj.join("lakefile.toml"), "name = \"proj\"\n").expect("write");
        config(
            dir.path(),
            &format!(
                "default = \"t\"\n[env.t]\nimports = []\nengine = \"{eng}\"\nproject = \"{}\"\n",
                path_str(&proj)
            ),
        );
        let seen = dir.path().join("seen");
        let lake = format!(
            "printf '%s|%s\\n' \"${{ELAN_TOOLCHAIN-}}\" \"${{LEAN_PATH-}}\" >> {}; printf 'LEAN_PATH=/a\\n'",
            seen.display()
        );
        let path = fake_tools(dir.path(), &[("elan", "exit 1"), ("lake", &lake)]);

        let vars = [
            ("PATH", path.as_str()),
            ("ELAN_TOOLCHAIN", "leanprover/lean4:v2"),
            ("LEAN_PATH", "/other"),
        ];
        let got = run(&mut isolated(dir.path(), &vars), "");

        let seen = fs::read_to_string(&seen).unwrap_or_default();
        assert_eq!(seen, "|\n", "{}", got.err);
    }

    /// ja: 設定ファイルを読めないか起動できない理由があれば、起動せずに理由を表示して exit 1 で終わる
    #[story("G4")]
    #[test]
    fn 設定ファイルを読めないか起動できない理由があれば_起動せずに理由を表示して_exit_1_で終わる() {
        let dir = tmp();
        config(dir.path(), "default = \n");
        let got = run(&mut isolated(dir.path(), &[]), "");
        assert_eq!(got.code, 1, "{}", got.out);
        assert!(got.err.contains("設定ファイルを読めない"), "{}", got.err);

        // 設定が読めても、起動できない理由があれば同じく知らせる。
        config(dir.path(), NO_ENGINE);
        let path = tools_path(dir.path(), &[]);
        let got = run(&mut isolated(dir.path(), &[("PATH", &path)]), "");
        assert_eq!(got.code, 1, "{}", got.out);
        assert!(got.err.contains("elan が PATH に無い"), "{}", got.err);
        assert!(
            !got.out.contains("import Lean"),
            "起動してしまった: {}",
            got.out
        );
    }

    /// ja: ファイルを指定して leani を実行すると、そのファイルの宣言を使った入力を評価する
    #[story("B4")]
    #[test]
    fn ファイルを指定して_leani_を実行すると_そのファイルの宣言を使った入力を評価する() {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let file = dir.path().join("given.lean");
        fs::write(&file, "def given := 12\n").expect("write");

        let got = run(real(dir.path()).arg(&file), "given + 1\n");

        assert_eq!(got.code, 0, "{}", got.err);
        // パイプの入力は表示されないので、プロンプトと結果が同じ行に並ぶ。
        let answered = got.out.lines().any(|l| l.trim_start_matches("λ> ") == "13");
        assert!(answered, "{}", got.out);
    }

    /// ja: LEANI_INIT にディレクトリを指定して leani を実行すると、init ファイルが読めないと表示する
    #[story("G2")]
    #[test]
    fn leani_init_にディレクトリを指定して_leani_を実行すると_init_ファイルが読めないと表示する() {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let init = dir.path().join("init.d");
        fs::create_dir(&init).expect("mkdir");

        let got = run(real(dir.path()).env("LEANI_INIT", &init), "");

        let all = format!("{}{}", got.out, got.err);
        assert!(
            all.contains(&format!("{} が読めない", init.display())),
            "{all}"
        );
    }

    /// ja: LEANI_INIT に無いファイルを指定して leani を実行すると、init ファイルが無いと表示する
    #[story("G2", "G4")]
    #[test]
    fn leani_init_に無いファイルを指定して_leani_を実行すると_init_ファイルが無いと表示する() {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let init = dir.path().join("missing.lean");

        let got = run(real(dir.path()).env("LEANI_INIT", &init), "");

        let all = format!("{}{}", got.out, got.err);
        assert!(
            all.contains(&format!("init ファイルが無い: {}", init.display())),
            "{all}"
        );
    }

    /// ja: LEANI_INIT を指定せずに、決まった場所に init ファイルが無いまま leani を実行すると、init ファイルについて表示せずに入力を評価する
    #[story("G2")]
    #[test]
    fn leani_init_を指定せずに_決まった場所に_init_ファイルが無いまま_leani_を実行すると_init_ファイルについて表示せずに入力を評価する()
     {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);

        let got = run(
            real(dir.path())
                .env_remove("LEANI_INIT")
                .env("XDG_CONFIG_HOME", dir.path()),
            "1 + 1\n",
        );

        let all = format!("{}{}", got.out, got.err);
        assert!(!all.contains("init"), "{all}");
        assert!(
            got.out.lines().any(|l| l.trim_start_matches("λ> ") == "2"),
            "{all}"
        );
    }

    /// ja: 出力先が閉じると、panic せずに exit 0 で終わる
    #[story("F4")]
    #[test]
    fn 出力先が閉じると_panic_せずに_exit_0_で終わる() {
        // `leani < file | head -1` で head が先に終了したとき。書けないまま続けても
        // 誰も読まないので、入力の残りは実行せずに終わる。
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let mut child = real(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        drop(child.stdout.take());
        let mut stdin = child.stdin.take().expect("stdin");
        // leani が先に終了していたら書けないが、そのときも終了コードで確かめる。
        let _ = stdin.write_all(b"1 + 1\n2 + 2\n");
        drop(stdin);
        let got = child.wait_with_output().expect("wait");
        let err = String::from_utf8_lossy(&got.stderr);
        assert!(!err.contains("panicked"), "{err}");
        assert_eq!(got.status.code(), Some(0), "{err}");
    }

    /// 端末の Ctrl-C は leani にだけ届く (子プロセスは別のセッションにある)。
    /// そこで、偽のコマンドから leani に SIGINT を送る。
    const SEND_SIGINT: &str = "kill -INT $PPID; sleep 30";

    /// ja: エンジンの用意の途中で Ctrl-C を押すと、手動の手順を表示せずに exit 130 で終わる
    #[story("G3")]
    #[test]
    fn エンジンの用意の途中で_ctrl_c_を押すと_手動の手順を表示せずに_exit_130_で終わる() {
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let lean = "echo 'Lean (version 4.1.0, arm64-apple-darwin, commit 0, Release)'";
        let path = fake_tools(
            dir.path(),
            &[
                ("elan", ""),
                ("git", SEND_SIGINT),
                ("lake", ""),
                ("lean", lean),
            ],
        );

        let got = run(isolated(dir.path(), &[("PATH", &path)]).arg("--setup"), "");

        assert_eq!(got.code, 130, "{}{}", got.out, got.err);
        assert!(!got.err.contains("手動で用意する場合"), "{}", got.err);
    }

    /// ja: バージョンを調べている途中で Ctrl-C を押すと、exit 130 で終わる
    #[story("G3")]
    #[test]
    fn バージョンを調べている途中で_ctrl_c_を押すと_exit_130_で終わる() {
        // elan は lean --version の中で toolchain を取得することがあるので、ここでも
        // 時間がかかる。中断を「バージョンが分からない」にすると exit 1 で終わる。
        let dir = tmp();
        config(dir.path(), NO_ENGINE);
        let path = fake_tools(
            dir.path(),
            &[
                ("elan", ""),
                ("git", ""),
                ("lake", ""),
                ("lean", SEND_SIGINT),
            ],
        );

        let got = run(isolated(dir.path(), &[("PATH", &path)]).arg("--setup"), "");

        assert_eq!(got.code, 130, "{}{}", got.out, got.err);
    }

    /// ja: -V を付けて実行すると、環境と Lean のバージョンと設定ファイルの場所を表示する
    #[story("G7")]
    #[test]
    fn v_を付けて実行すると_環境と_lean_のバージョンと設定ファイルの場所を表示する() {
        let dir = tmp();
        let eng = toolchain_dir(dir.path(), "eng", "leanprover/lean4:v1");
        let conf = config(dir.path(), &with_engine(&eng));

        let got = run(isolated(dir.path(), &[]).arg("-V"), "");

        assert_eq!(got.code, 0, "{}", got.err);
        assert!(got.out.contains("環境:     t (import Lean)"), "{}", got.out);
        assert!(
            got.out.contains("Lean:     leanprover/lean4:v1"),
            "{}",
            got.out
        );
        assert!(got.out.contains(&conf), "{}", got.out);
    }
}

mod 略記の一覧 {
    //! ja: 略記の一覧
    //!
    //! `:abbrev` の表示。`man ascii` のように、キーと記号の組を複数の列に並べる。
    use super::*;

    /// ja: 入力で始まるキーの略記だけを、先頭のバックスラッシュの有無によらず返す
    #[story("C7")]
    #[test]
    fn 入力で始まるキーの略記だけを_先頭のバックスラッシュの有無によらず返す() {
        let got = abbrev_lookup("le");
        assert!(got.contains(&("le", "≤")), "{got:?}");
        assert!(got.iter().all(|(k, _)| k.starts_with("le")), "{got:?}");
        assert_eq!(abbrev_lookup("\\le"), got);
    }

    /// ja: 記号には、その記号に変換される略記を返す
    #[story("C7")]
    #[test]
    fn 記号には_その記号に変換される略記を返す() {
        let keys: Vec<&str> = abbrev_lookup("→").into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["->", "imp", "r", "r-", "rightarrow", "to"]);
    }

    /// ja: 列の下まで並べたら、右の列に続ける
    #[story("C7")]
    #[test]
    fn 列の下まで並べたら_右の列に続ける() {
        let pairs = [("a", "α"), ("b", "β"), ("c", "γ")];
        let got = abbrev_table(&pairs, 13);
        assert_eq!(
            got.split('\n').collect::<Vec<_>>(),
            ["\\a α   \\c γ", "\\b β"]
        );
    }

    /// ja: 全角の文字を 2 文字分の幅として列をそろえる
    #[story("C7")]
    #[test]
    fn 全角の文字を_2_文字分の幅として列をそろえる() {
        let pairs = [("x", "あ"), ("y", "b"), ("z", "c"), ("w", "d")];
        let got = abbrev_table(&pairs, 12);
        assert_eq!(
            got.split('\n').collect::<Vec<_>>(),
            ["\\x あ   \\z c", "\\y b    \\w d"]
        );
    }

    /// ja: 幅が広いほど、幅に収まる範囲で列を増やす
    #[story("C7")]
    #[test]
    fn 幅が広いほど_幅に収まる範囲で列を増やす() {
        let pairs = abbrev_lookup("");
        let rows: Vec<usize> = [40, 80, 120]
            .into_iter()
            .map(|width| {
                let table = abbrev_table(&pairs, width);
                let lines: Vec<&str> = table.split('\n').collect();
                assert!(lines.iter().all(|line| cell_width(line) <= width));
                lines.len()
            })
            .collect();
        // 40 では、いちばん長いキー (25 文字) の列と並べると幅を超えるので 1 列になる。
        let n = pairs.len();
        assert_eq!(rows, [n, n.div_ceil(2), n.div_ceil(4)]);
    }
}
