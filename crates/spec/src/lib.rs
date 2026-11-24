//! テストとユーザーストーリーから `docs/spec.md` を生成する。
//! 手で書いた一覧は必ずコードより古くなるので、手で書き足す場所は作らない。
//!
//! ```text
//! docs/stories.toml           誰の何を助けるか。コードからは分からないので、ここが情報源
//! crates/leani/tests/*.rs     それを確かめているテスト。doc の ja: の行が仕様の文になる
//! tests/test_*.py             Jupyter のカーネルのテスト (Python 版)
//! ```
//!
//! ```text
//! cargo run -p spec              # docs/spec.md を書き直す
//! cargo run -p spec -- --check   # 生成結果と違えば 1 を返す
//! ```
//!
//! 各テストは `#[story(...)]` (カーネルのテストでは `@story(...)`) で、対象にするストーリーを
//! 指定する。対応は多対多でよい。テストの分け方はテストの都合 (失敗する理由が 1 つになるように、
//! なるべく速い層でテストするように) で決め、ストーリーは、テストが足りているかを数える表として
//! 使う。テストが 0 件のストーリーには「確かめているテストが無い。」と表示し、`unbuilt` にある
//! ストーリーには「まだ作っていない。」と表示する。
//!
//! Rust では、`#[test]` か `#[proptest]` の付いた関数をテストと見なし、テストを含む `mod` を
//! describe と見なす。テストの文は関数の doc comment (`///`) の `ja:` の行から読み、
//! describe の文は `mod` の中の doc comment (`//!`) の `ja:` の行から読む。
//!
//! Python のテストは行単位で読む。`def describe_` の行をインデントで入れ子にし、その中で
//! `@story(...)` の行 (1 行で書く) の次にある `def` をテストと見なす。describe とテストの文は、`def` の
//! すぐ後ろの docstring の `ja:` の行から読む。Python の構文を解析する crate は使わない。
//! カーネルのテストは数が少なく、書き方も決まっているので、行単位で足りる。
//!
//! `docs/spec.md` に載るのに実行されないことがあるテストと、実行されるのに `docs/spec.md` に
//! 載らないテストは、エラーにする。Rust では、`#[ignore]`、`#[cfg]`、`#[cfg_attr]` の付いたテストと `mod`、
//! 先頭に `#![cfg]` のあるファイル。Python では、skip と xfail のマーカー、`pytestmark`、
//! `if` や `for` や `with` の下の describe とテスト、`del` で消すか別の値を入れた `def` の名前、
//! ファイルか describe の直下で呼んだ `pytest.skip()` と `pytest.importorskip()`、describe の
//! 直下の `return`。
//! どちらでも、`crates/leani/tests/` と `tests/` のサブディレクトリに置いたテストのファイル。
//! テストの中で `pytest.skip()` を呼んだときは、`tests/stories.py` が実行の結果で見つける。
//!
//! テストの関数名と `mod` の名前は、`ja:` の文から作る ([`ident`])。名前が違えばエラーにする。
//! 名前を別に考えなくてよいように、名前は文から機械的に決める。
//!
//! 文は `ja:` の後ろに 1 行で書く。`ja:` の次の行に続きを書くと、続きを読み落とすので
//! エラーにする。doc のほかの行には、テストの説明を自由に書いてよい。
//!
//! 文に `\` を書かない。Python の docstring では `\` がエスケープになり、Rust と Python で
//! 同じ文を書くテストがあるため。

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use syn::punctuated::Punctuated;
use syn::{AttrStyle, Attribute, Expr, ExprLit, Item, Lit, LitStr, Meta, Token};
use unicode_normalization::UnicodeNormalization;

/// 生成するファイル (リポジトリの直下から)。
pub const OUT: &str = "docs/spec.md";

/// ファイルの先頭。
const HEAD: &str =
    "<!-- crates/spec が crates/leani/tests/ と tests/ から生成する。手で編集しない。 -->

# leani の性質一覧

`docs/stories.toml` のストーリーごとに、それを確かめているテストの文を並べたもの。
ここに載るテストは、すべて `cargo nextest run` (層 kernel は `uv run pytest`) で実行される。
ストーリーかテストを足すか消したとき、テストの文か場所を変えたときは、次のコマンドで
生成し直す。

    cargo run -p spec

";

/// ストーリーとテストの件数の行。
fn count(stories: usize, tests: usize) -> String {
    format!(
        "ストーリー {stories} 件、テスト {tests} 件。括弧の中はテストの場所\n(層 / describe)。\n"
    )
}

/// `unbuilt` にあるストーリーの本文。
const UNBUILT: &str = "まだ作っていない。\n";

/// テストが 0 件のストーリーの本文。
const UNTESTED: &str = "**確かめているテストが無い。**\n";

/// リポジトリの直下。cwd によらずに決まるように、この crate の場所から求める。
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ---------------------------------------------------------------- ストーリー

/// `en` のような知らないキーはエラーにする。日本語だけで書くので、英語の文を消し忘れないため。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: String,
    pub ja: String,
}

/// ストーリーの文は、テストの文と違って Python の docstring に書かないので、`\` を書いてよい。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Story {
    pub id: String,
    pub ja: String,
}

/// `docs/stories.toml` の中身。書いた順に `docs/spec.md` に並べるので、`[[group]]` と `[[story]]` の
/// 配列で書く。各ストーリーは、id が group の id の後ろに数字を続けたものになる group の下に並ぶ。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stories {
    pub unbuilt: Vec<String>,
    pub group: Vec<Group>,
    pub story: Vec<Story>,
}

impl Stories {
    fn has(&self, sid: &str) -> bool {
        self.story.iter().any(|s| s.id == sid)
    }
}

pub fn stories(root: &Path) -> Result<Stories, String> {
    let path = root.join("docs/stories.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

// ------------------------------------------------------------------ 文を読む

/// doc の行から `ja:` の文を読む。`at` はエラーに出す場所。
///
/// `ja:` の行が 2 つあるとき、`ja:` の行の次の行が空行でないとき、`en:` の行があるときは
/// エラーにする。2 つ目は、文を 2 行に分けて書いたときに 2 行目を読み落とさないため。
/// 3 つ目は、日本語だけで書くので、英語の文を消し忘れないため。
fn text(lines: &[String], at: &str) -> Result<Option<String>, String> {
    let (ja, _) = lines.iter().try_fold((None, false), |(ja, after), line| {
        let line = line.trim();
        match (line.strip_prefix("ja:"), ja) {
            (Some(_), Some(_)) => Err(format!("ja: が 2 つある: {at}")),
            (Some(text), None) => Ok((Some(text.trim().to_string()), true)),
            (None, _) if line.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("en:")) => {
                Err(format!("en: の行は書かない。文は ja: の行だけに書く: {at}"))
            }
            (None, _) if after && !line.is_empty() => {
                Err(format!("ja: の次の行に続きがある: {at}"))
            }
            (None, ja) => Ok((ja, false)),
        }
    })?;
    Ok(ja)
}

/// doc の `ja:` の文。無いか空のときと、`\` かタブのような制御文字があるときは、エラーにする。
fn sentence(lines: &[String], at: &str) -> Result<String, String> {
    match text(lines, at)?.filter(|s| !s.is_empty()) {
        None => Err(format!("doc に ja: の文が無い: {at}")),
        Some(ja) if ja.contains('\\') => Err(format!("ja: の文に \\ がある: {at}")),
        Some(ja) if ja.chars().any(char::is_control) => {
            Err(format!("ja: の文に制御文字がある: {at}"))
        }
        Some(ja) => Ok(ja),
    }
}

// ------------------------------------------------------------------ 名前

/// `ja:` の文から作る識別子。小文字にし、識別子に使えない文字 (Unicode の XID_Continue で
/// ない文字と `NOT_IN_NAMES`) と `_` の並びを 1 つの `_` にして、両端の `_` を消す。
pub fn ident(ja: &str) -> String {
    ja.to_lowercase()
        .split(|c: char| {
            c == '_' || NOT_IN_NAMES.contains(&c) || !unicode_ident::is_xid_continue(c)
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

/// XID_Continue だが、名前に残さない文字。`・` は Unicode 15.1 で XID_Continue になったので、
/// Unicode 15.0 までの Python 3.12 以前では、名前に `・` があると SyntaxError になる。
/// 半角の `･` は NFKC で `・` になる。
const NOT_IN_NAMES: &[char] = &['・', '･'];

/// 名前を付けるもの。使えない名前が、種類ごとに違う。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    RustTest,
    RustMod,
    PyTest,
    PyDescribe,
}

/// Rust か Python のキーワード。Rust の予約語も含める。
const KEYWORDS: &[&str] = &[
    "abstract", "and", "as", "assert", "async", "await", "become", "box", "break", "class",
    "const", "continue", "crate", "def", "del", "do", "dyn", "elif", "else", "enum", "except",
    "extern", "false", "final", "finally", "fn", "for", "from", "gen", "global", "if", "impl",
    "import", "in", "is", "lambda", "let", "loop", "macro", "match", "mod", "move", "mut",
    "nonlocal", "not", "or", "override", "pass", "priv", "pub", "raise", "ref", "return", "self",
    "static", "struct", "super", "trait", "true", "try", "type", "typeof", "unsafe", "unsized",
    "use", "virtual", "where", "while", "with", "yield",
];

/// テストのファイルが使える crate の名前。`mod` の名前がこれと同じだと、`use` が `mod` を指す。
/// `crates/leani/Cargo.toml` の依存をすべて含むことは、単体テストで確かめる。
const CRATES: &[&str] = &[
    "alloc",
    "chrono",
    "dev_checks",
    "core",
    "crossterm",
    "leani",
    "leani_core",
    "leani_read",
    "nix",
    "portable_pty",
    "proptest",
    "reedline",
    "regex",
    "serde_json",
    "sha1_smol",
    "signal_hook",
    "spec",
    "std",
    "story",
    "tempfile",
    "terminal_size",
    "test_strategy",
    "toml",
    "ureq",
    "vt100",
];

/// `ja:` の文から作った名前を使えない理由。
fn unusable(id: &str, kind: Kind) -> Option<&'static str> {
    if !id.starts_with(unicode_ident::is_xid_start) {
        // 数字で始まる文から作った名前は、識別子にならない。
        Some("識別子の先頭に使えない文字で始まる")
    } else if id.nfkc().collect::<String>() != id {
        // Python は名前を NFKC で正規化するので、書いた名前と pytest が集める名前が違う。
        Some("NFKC で正規化すると変わる")
    } else if kind != Kind::PyDescribe && KEYWORDS.contains(&id) {
        Some("キーワードと同じになる")
    } else if kind == Kind::RustMod && CRATES.contains(&id) {
        Some("crate の名前と同じになる")
    } else if kind == Kind::PyTest && id.starts_with("describe") {
        // pytest-describe は describe で始まる関数を describe として集め、テストとして実行しない。
        Some("describe で始まる")
    } else {
        None
    }
}

/// `name` が `ja:` の文から作った名前と同じか確かめる。Python の describe は前に `describe_` を
/// 付ける。名前は文から機械的に決まるので、書く人が考えるのは文だけになる。
fn named(name: &str, ja: &str, kind: Kind, at: &str) -> Result<(), String> {
    let id = ident(ja);
    let want = match kind {
        Kind::PyDescribe => format!("describe_{id}"),
        Kind::RustTest | Kind::RustMod | Kind::PyTest => id.clone(),
    };
    match unusable(&id, kind) {
        Some(why) => Err(format!(
            "ja: の文から作る名前 {want} は、{why}。ja: の文を書き直す: {at}"
        )),
        None if name == want => Ok(()),
        None => Err(format!(
            "名前が ja: の文から作る名前と違う。{want} にする: {at}"
        )),
    }
}

/// doc comment の行。`inner` なら `//!` を、そうでなければ `///` を読む。
///
/// syn は、`mod` の外に書いた `///` と中に書いた `//!` を同じ `attrs` に入れるので、
/// 書いた場所で分ける。
fn doc_lines(attrs: &[Attribute], inner: bool) -> Vec<String> {
    attrs
        .iter()
        .filter(|a| matches!(a.style, AttrStyle::Inner(_)) == inner && a.path().is_ident("doc"))
        .filter_map(|a| match &a.meta {
            Meta::NameValue(nv) => match &nv.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(s), ..
                }) => Some(s.value()),
                _ => None,
            },
            _ => None,
        })
        // 空の `///` は空の文字列になり、`lines` では 0 行になるので、`split` で分ける。
        .flat_map(|s| s.split('\n').map(str::to_string).collect::<Vec<_>>())
        .collect()
}

// ------------------------------------------------------------ テストを集める

/// テスト 1 件。`name` は関数名、`what` は doc の `ja:` の文、`place` は「層 / describe」。
pub struct Test {
    pub name: String,
    pub what: String,
    pub place: String,
    pub stories: Vec<String>,
}

/// `#[story(...)]` に書かれたストーリー番号。付いていなければ空。番号を文字列で書いて
/// いなければエラーにする。`story` のマクロは何でも受け付けるので、コンパイルは通る。
fn marked(attrs: &[Attribute], at: &str) -> Result<Vec<String>, String> {
    attrs
        .iter()
        .filter(|a| a.path().segments.last().is_some_and(|s| s.ident == "story"))
        .map(|a| {
            a.parse_args_with(Punctuated::<LitStr, Token![,]>::parse_terminated)
                .map(|ids| ids.iter().map(LitStr::value).collect::<Vec<_>>())
                .map_err(|_| format!("#[story(...)] の番号は \"A1\" のように文字列で書く: {at}"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.concat())
}

/// `#[test]` か `#[proptest]` が付いているか。テストはこの 2 つの属性で見分ける。
fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test" || s.ident == "proptest")
    })
}

/// `#[ignore]`、`cfg(test)` 以外の `#[cfg]`、`#[cfg_attr]` のどれかが付いているか。
/// どれかが付いたテストは、`cargo nextest run` で実行されないことがある。`#[cfg_attr]` は中身を
/// 読まずにすべて含める。`#[cfg_attr(unix, ignore)]` のように、条件によって `ignore` か
/// `cfg` になるため。`#[core::prelude::v1::ignore]` のようなパスでも、最後の名前で判定する。
fn skipped(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        let last = a.path().segments.last().map(|s| s.ident.to_string());
        match last.as_deref() {
            Some("ignore" | "cfg_attr") => true,
            Some("cfg") => a
                .meta
                .require_list()
                .map_or(true, |l| l.tokens.to_string() != "test"),
            _ => false,
        }
    })
}

/// `mod x;` の中身。`dir` にある `x.rs` か `x/mod.rs` を読む。
fn mod_file(dir: &Path, name: &str) -> Result<syn::File, String> {
    let path = [
        dir.join(format!("{name}.rs")),
        dir.join(name).join("mod.rs"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .ok_or_else(|| format!("mod {name}; のファイルが無い: {}", dir.display()))?;
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    syn::parse_file(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// 外側の describe の文と内側の場所を ` / ` でつなぐ。内側が空なら外側だけ。
fn nest(outer: &str, inner: &str) -> String {
    match inner {
        "" => outer.to_string(),
        _ => format!("{outer} / {inner}"),
    }
}

/// Rust のテストファイル 1 つのテスト。場所は「層 / describe」で、`mod` の外のテストは
/// 層の名前だけにする。`dir` は、`mod x;` と書いたときに `x` のファイルを探すディレクトリ。
fn rust_tests(items: &[Item], layer: &str, dir: &Path) -> Result<Vec<Test>, String> {
    Ok(descend(items, layer, dir)?
        .into_iter()
        .map(|t| Test {
            place: nest(layer, &t.place),
            ..t
        })
        .collect())
}

/// テストのファイル 1 つのテスト。ファイルの先頭に `#![cfg]` か `#![ignore]` があり、
/// テストを含むならエラーにする。
fn rust_file(file: &syn::File, layer: &str, dir: &Path) -> Result<Vec<Test>, String> {
    let tests = rust_tests(&file.items, layer, dir)?;
    match skipped(&file.attrs) && !tests.is_empty() {
        true => Err(format!("実行されないことがあるテスト: {layer}")),
        false => Ok(tests),
    }
}

/// `mod` を再帰的にたどってテストを集める。テストを含む `mod` が describe になる。
/// `mod` は入れ子にでき、返すテストの場所は、`items` の中の describe の文を ` / ` で
/// つないだもの。`at` は、エラーに出すための `mod` の名前の並び。
///
/// 次の書き方はエラーにする。どれも、`docs/spec.md` と実行されるテストがずれても気づけない。
///
/// ```text
/// #[story] が付いているのにテストの属性が無い関数   実行されないのに載る
/// #[ignore]、#[cfg]、#[cfg_attr] が付いたテストと mod  実行されないことがあるのに載る
/// 直下のマクロ (proptest! など)                   中のテストを読めないので載らない
/// #[path] の付いた mod                            ファイルを探さないので載らない
/// 同じ文の mod が並ぶ                             2 つの mod のテストが 1 つの describe に載る
/// ```
fn descend(items: &[Item], at: &str, dir: &Path) -> Result<Vec<Test>, String> {
    let found = items
        .iter()
        .map(|item| item_tests(item, at, dir))
        .collect::<Result<Vec<_>, String>>()?;
    let same = repeated(found.iter().filter_map(|(m, _)| m.as_deref()))
        .first()
        .copied();
    match same {
        Some(same) => Err(format!("同じ文の mod が並んでいる: {at} / {same}")),
        None => Ok(found.into_iter().flat_map(|(_, tests)| tests).collect()),
    }
}

/// 1 つの item のテスト。item がテストを含む `mod` なら、その文も返す。
fn item_tests(item: &Item, at: &str, dir: &Path) -> Result<(Option<String>, Vec<Test>), String> {
    match item {
        Item::Mod(m) if m.attrs.iter().any(|a| a.path().is_ident("path")) => Err(format!(
            "#[path] の付いた mod は読まない: {at} / {}",
            m.ident
        )),
        Item::Mod(m) => {
            let ident = m.ident.to_string();
            let inside = format!("{at} / {ident}");
            let sub = dir.join(&ident);
            // `mod x;` のファイルの先頭の `#![cfg]` は、`m.attrs` ではなく `file.attrs` にある。
            let (docs, tests, skip) = match &m.content {
                Some((_, inner)) => (
                    doc_lines(&m.attrs, true),
                    descend(inner, &inside, &sub)?,
                    skipped(&m.attrs),
                ),
                None => {
                    let file = mod_file(dir, &ident)?;
                    (
                        doc_lines(&file.attrs, true),
                        descend(&file.items, &inside, &sub)?,
                        skipped(&m.attrs) || skipped(&file.attrs),
                    )
                }
            };
            match (skip, tests.is_empty()) {
                (true, false) => Err(format!("実行されないことがあるテスト: {inside}")),
                (_, true) => Ok((None, tests)),
                (false, false) => {
                    let name = sentence(&docs, &format!("mod {inside}"))?;
                    named(&ident, &name, Kind::RustMod, &format!("mod {inside}"))?;
                    let tests = tests
                        .into_iter()
                        .map(|t| Test {
                            place: nest(&name, &t.place),
                            ..t
                        })
                        .collect();
                    Ok((Some(name), tests))
                }
            }
        }
        Item::Macro(m) if m.ident.is_none() => Err(format!(
            "マクロの中のテストは読めない: {at} / {}!",
            m.mac
                .path
                .segments
                .last()
                .map_or(String::new(), |s| s.ident.to_string())
        )),
        Item::Fn(f) if is_test(&f.attrs) && skipped(&f.attrs) => Err(format!(
            "実行されないことがあるテスト: {at} / {}",
            f.sig.ident
        )),
        Item::Fn(f) if is_test(&f.attrs) => {
            let name = f.sig.ident.to_string();
            let here = format!("{at} / {name}");
            let what = sentence(&doc_lines(&f.attrs, false), &here)?;
            named(&name, &what, Kind::RustTest, &here)?;
            Ok((
                None,
                vec![Test {
                    name,
                    what,
                    place: String::new(),
                    stories: marked(&f.attrs, &here)?,
                }],
            ))
        }
        Item::Fn(f) => match marked(&f.attrs, &format!("{at} / {}", f.sig.ident))?.is_empty() {
            true => Ok((None, Vec::new())),
            false => Err(format!(
                "テストでない関数に #[story] が付いている: {at} / {}",
                f.sig.ident
            )),
        },
        _ => Ok((None, Vec::new())),
    }
}

/// Python の 1 行を左から読んでいるときの状態。
#[derive(Clone, Copy)]
enum Lex {
    Code,
    /// `'` か `"` の文字列。行の中で閉じる。
    Short(char),
    /// 三重引用符の文字列。行をまたいで続く。
    Long(&'static str),
}

/// 1 行を左から読み、行の終わりで開いたままの三重引用符を返す。`open` は、行の始まりで
/// 開いている三重引用符。引用符の中の `#` と三重引用符、`#` のコメントの中の引用符は
/// 文字列の始まりと終わりにしない。三重引用符を閉じた行の残りも読む。
fn string_after(line: &str, open: Option<&'static str>) -> Option<&'static str> {
    let mut lex = open.map_or(Lex::Code, Lex::Long);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let triple = if c == '"' { "\"\"\"" } else { "'''" };
        let (next, used) = match (lex, c) {
            (Lex::Code, '#') => return None,
            (Lex::Code, '"' | '\'') if rest.starts_with(triple) => (Lex::Long(triple), 3),
            (Lex::Code, '"' | '\'') => (Lex::Short(c), 1),
            (Lex::Short(_) | Lex::Long(_), '\\') => {
                (lex, 1 + rest[1..].chars().next().map_or(0, char::len_utf8))
            }
            (Lex::Short(q), c) if c == q => (Lex::Code, 1),
            (Lex::Long(q), _) if rest.starts_with(q) => (Lex::Code, 3),
            _ => (lex, c.len_utf8()),
        };
        lex = next;
        rest = &rest[used..];
    }
    match lex {
        Lex::Long(q) => Some(q),
        Lex::Code | Lex::Short(_) => None,
    }
}

/// Python のブロックの種類。
enum Scope {
    /// ファイルの直下。
    Top,
    /// `def describe_`。中身は describe の文。
    Describe(String),
    /// `class`。pytest-describe は中の関数を集めない。
    Class,
    /// ほかの `def`。テストの中の `def` を、describe の直下の `def` と区別するために数える。
    Function,
    /// `if`、`for`、`with` などのブロック。この下の describe とテストは、実行されないことがある。
    Block,
}

/// 開いているブロック。`names` は直下の `def` と `class` の名前、`describes` は直下の
/// describe の文。どちらも重複を見つけるために持つ。
struct Frame {
    indent: Option<usize>,
    scope: Scope,
    names: Vec<String>,
    describes: Vec<String>,
}

impl Frame {
    fn new(indent: Option<usize>, scope: Scope) -> Self {
        Frame {
            indent,
            scope,
            names: Vec::new(),
            describes: Vec::new(),
        }
    }
}

/// docstring を待っている `def`。
enum Waiting {
    Describe {
        name: String,
        indent: usize,
    },
    Test {
        name: String,
        place: String,
        stories: Vec<String>,
    },
}

impl Waiting {
    fn name(&self) -> &str {
        match self {
            Waiting::Describe { name, .. } | Waiting::Test { name, .. } => name,
        }
    }
}

/// docstring を読んでいるところ。
enum Doc {
    Off,
    /// `def` の行を読んだが、docstring はまだ始まっていない。`bool` は、`def` の行が `:` で
    /// 終わったか。引数を複数行に書くと、`def` の行は `):` の行で終わる。
    Before(Waiting, bool),
    /// docstring の中。読んだ行をためる。
    Inside(Waiting, Vec<String>),
}

struct Scan {
    frames: Vec<Frame>,
    /// 次の `def` に付く `@story` の番号。
    pending: Vec<String>,
    /// 次の `def` に `@pytest.fixture` が付いているか。
    fixture: bool,
    /// 開いている三重引用符。閉じるまで行を読まない。
    string: Option<&'static str>,
    doc: Doc,
    out: Vec<Test>,
}

/// `"""` だけの行か。describe とテストの docstring は、この行で始めてこの行で閉じる。
fn quotes(body: &str) -> bool {
    body.trim_end() == "\"\"\""
}

/// Python のテストファイルを行単位で読む。describe はインデントで入れ子にする。
///
/// 三重引用符の中の行は読まない。セルの中身として書いた `def fib` を関数と見なすと、
/// インデントが 0 なので、開いている describe を閉じてしまう。
///
/// describe の中で `@story` を付けた関数をテストと見なす。pytest-describe は describe の
/// 中の `_` で始まらない関数をすべてテストとして集めるので、名前に接頭辞は要らない。
/// describe の外や `class` の中で `@story` を付けた関数はエラーにする。pytest-describe は
/// これを集めないので、実行されないテストが `docs/spec.md` に載る。反対に、`@story` の無い
/// テストは `tests/stories.py` が実行する前に失敗させる。
///
/// 同じブロックの直下に同じ名前の `def` が 2 つあるとエラーにする。後の `def` が前の
/// テストや describe を隠すので、pytest は前のものを集めないのに、ここでは載せてしまう。
fn python_tests(text: &str, layer: &str) -> Result<Vec<Test>, String> {
    let start = Scan {
        frames: vec![Frame::new(None, Scope::Top)],
        pending: Vec::new(),
        fixture: false,
        string: None,
        doc: Doc::Off,
        out: Vec::new(),
    };
    let done = text
        .lines()
        .try_fold(start, |scan, line| python_line(scan, line, layer))?;
    match done.doc {
        Doc::Off if done.string.is_some() => {
            Err(format!("三重引用符の文字列が閉じていない: {layer}"))
        }
        Doc::Off => Ok(done.out),
        Doc::Before(w, _) => Err(no_doc(layer, &w)),
        Doc::Inside(w, _) => Err(format!(
            "docstring が閉じていない。\"\"\" だけの行で閉じる: {layer} / {}",
            w.name()
        )),
    }
}

/// `def` のすぐ後ろに docstring が無いときのエラー。
fn no_doc(layer: &str, w: &Waiting) -> String {
    format!(
        "def のすぐ後ろに、\"\"\" だけの行で始めて \"\"\" だけの行で閉じる docstring を書く: {layer} / {}",
        w.name()
    )
}

/// 行のコードの部分。`#` から後ろのコメントを外す。引用符の中の `#` は考えないので、
/// `@story` の行、`del` の行、`return` の行のように、文字列に `#` を書かない行だけに使う。
fn code(body: &str) -> &str {
    body.split('#').next().unwrap_or(body).trim_end()
}

/// `def` の行がこの行で終わるか。行の後ろのコメントは見ない。
fn ends_header(body: &str) -> bool {
    body.split(" #")
        .next()
        .unwrap_or(body)
        .trim_end()
        .ends_with(':')
}

/// ブロックを始める行か。`match` と `case` は名前にも使えるので、`:` で終わる行だけにする。
fn opens_block(body: &str) -> bool {
    let body = body.strip_prefix("async ").unwrap_or(body);
    match body
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
    {
        Some("if" | "elif" | "else" | "for" | "while" | "with" | "try" | "except" | "finally") => {
            true
        }
        Some("match" | "case") => ends_header(body),
        _ => false,
    }
}

/// `del a, b` で消す名前か、`a = ...` か `a: T = ...` で値を入れ直す名前。
fn rebound(body: &str) -> Vec<&str> {
    match body.strip_prefix("del ") {
        Some(rest) => rest.split(',').map(str::trim).collect(),
        None => {
            let end = body
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(body.len());
            let (name, rest) = body.split_at(end);
            let assigns = (rest.starts_with(" =") && !rest.starts_with(" =="))
                || (rest.starts_with(':') && rest.contains(" = "));
            match !name.is_empty() && assigns {
                true => vec![name],
                false => Vec::new(),
            }
        }
    }
}

/// `@story("J1", "E3")` の番号。番号は二重引用符の文字列で書く。
fn story_ids(body: &str, layer: &str) -> Result<Vec<String>, String> {
    let inside = code(body)
        .strip_prefix("@story(")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or("");
    inside
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| {
            a.strip_prefix('"')
                .and_then(|a| a.strip_suffix('"'))
                .map(str::to_string)
                .ok_or_else(|| {
                    format!("@story の番号は \"J1\" のように二重引用符で書く: {layer} / {body}")
                })
        })
        .collect()
}

/// Python の 1 行を読む。
fn python_line(mut scan: Scan, line: &str, layer: &str) -> Result<Scan, String> {
    let body = line.trim_start();
    match std::mem::replace(&mut scan.doc, Doc::Off) {
        Doc::Inside(w, lines) if quotes(body) => return finish(scan, w, &lines, layer),
        // `ja: 文"""` のように閉じると、閉じたことに気づかずに後ろの行を docstring として読む。
        Doc::Inside(w, _) if body.contains("\"\"\"") => {
            return Err(format!(
                "docstring は \"\"\" だけの行で閉じる: {layer} / {}",
                w.name()
            ));
        }
        Doc::Inside(w, lines) => {
            scan.doc = Doc::Inside(w, lines.into_iter().chain([body.to_string()]).collect());
            return Ok(scan);
        }
        Doc::Before(w, true) if quotes(body) => {
            scan.doc = Doc::Inside(w, Vec::new());
            return Ok(scan);
        }
        // `def` の行と docstring の間には、空行とコメントだけを書ける。
        Doc::Before(w, true) if body.is_empty() || body.starts_with('#') => {
            scan.doc = Doc::Before(w, true);
            return Ok(scan);
        }
        Doc::Before(w, true) => return Err(no_doc(layer, &w)),
        Doc::Before(w, false)
            if ["def ", "async def ", "@", "class "]
                .iter()
                .any(|p| body.starts_with(p)) =>
        {
            return Err(no_doc(layer, &w));
        }
        Doc::Before(w, false) => {
            scan.doc = Doc::Before(w, ends_header(body));
            return Ok(scan);
        }
        Doc::Off => {}
    }
    let inside = scan.string;
    scan.string = string_after(line, inside);
    if inside.is_some() {
        return Ok(scan);
    }
    let indent = line.len() - body.len();
    if body.starts_with("pytestmark") || body.contains("mark.skip") || body.contains("mark.xfail") {
        // pytest が実行しないことがあるのに、`docs/spec.md` に載る。
        return Err(format!("実行されないことがあるテスト: {layer} / {body}"));
    }
    if body.starts_with('@') && body.contains("story(") && !body.starts_with("@story(") {
        return Err(format!("@story(...) と書く: {layer} / {body}"));
    }
    if body.starts_with("@story") && !code(body).ends_with(')') {
        // 次の行のストーリーを読まないので、テストが `docs/spec.md` に載らないか、ストーリーが減る。
        return Err(format!("@story(...) は 1 行で書く: {layer} / {body}"));
    }
    if body.starts_with("@story(") {
        scan.pending.extend(story_ids(body, layer)?);
        return Ok(scan);
    }
    if let Some(deco) = body.strip_prefix('@') {
        let path = deco.split('(').next().unwrap_or("").trim();
        scan.fixture |= path.rsplit('.').next() == Some("fixture");
        return Ok(scan);
    }
    if opens_block(body) {
        scan.frames
            .retain(|f| f.indent.is_none_or(|at| at < indent));
        scan.frames.push(Frame::new(Some(indent), Scope::Block));
        return Ok(scan);
    }
    // `if` などのブロックは名前の範囲を作らないので、外側のブロックの名前を見る。
    let owner = scan
        .frames
        .iter()
        .rev()
        .filter(|f| f.indent.is_none_or(|at| at < indent))
        .find(|f| !matches!(f.scope, Scope::Block))
        .filter(|f| matches!(f.scope, Scope::Top | Scope::Describe(_)));
    if owner.is_some() && code(body).contains("skip(") {
        // ファイルか describe をまとめて飛ばすと、テストの結果が出ないので
        // `tests/stories.py` も気づかない。
        return Err(format!("実行されないことがあるテスト: {layer} / {body}"));
    }
    let returns = code(body) == "return" || body.starts_with("return ");
    if returns && owner.is_some_and(|f| matches!(f.scope, Scope::Describe(_))) {
        // pytest-describe は describe を呼んで中の関数を集めるので、return の後ろの
        // describe とテストを集めない。
        return Err(format!(
            "describe の中に return を書かない: {layer} / {body}"
        ));
    }
    let gone = owner.and_then(|f| {
        rebound(code(body))
            .into_iter()
            .find(|n| f.names.iter().any(|m| m == n))
    });
    if let Some(name) = gone {
        // 後から消したり入れ直したりした describe とテストを、pytest は集めない。
        return Err(format!(
            "def の名前を消すか、別の値を入れている: {layer} / {name}"
        ));
    }
    let def = body
        .strip_prefix("async ")
        .unwrap_or(body)
        .strip_prefix("def ")
        .and_then(|rest| rest.split('(').next());
    let class = body
        .strip_prefix("class ")
        .and_then(|rest| rest.split(['(', ':']).next());
    let Some(name) = def.or(class).map(str::trim) else {
        return Ok(scan);
    };
    scan.frames
        .retain(|f| f.indent.is_none_or(|at| at < indent));
    let parent = scan.frames.len() - 1;
    if scan.frames[parent].names.iter().any(|n| n == name) {
        return Err(format!("同じ場所に同じ名前の def がある: {layer} / {name}"));
    }
    scan.frames[parent].names.push(name.to_string());
    let stories = std::mem::take(&mut scan.pending);
    let fixture = std::mem::take(&mut scan.fixture);
    if fixture && !stories.is_empty() {
        // pytest-describe は fixture をテストとして集めない。
        return Err(format!("fixture に @story が付いている: {layer} / {name}"));
    }
    let wanted = name.starts_with("describe_") || !stories.is_empty();
    if wanted && matches!(scan.frames[parent].scope, Scope::Block) {
        return Err(format!(
            "if、for、with などの下の describe とテストは、実行されないことがある: {layer} / {name}"
        ));
    }
    if class.is_some() {
        scan.frames.push(Frame::new(Some(indent), Scope::Class));
        return Ok(scan);
    }
    if name.starts_with("describe_") {
        if !stories.is_empty() {
            return Err(format!("describe に @story が付いている: {layer} / {name}"));
        }
        scan.doc = Doc::Before(
            Waiting::Describe {
                name: name.to_string(),
                indent,
            },
            ends_header(body),
        );
        return Ok(scan);
    }
    let names: Option<Vec<&str>> = scan.frames[1..]
        .iter()
        .map(|f| match &f.scope {
            Scope::Describe(d) => Some(d.as_str()),
            Scope::Top | Scope::Class | Scope::Function | Scope::Block => None,
        })
        .collect();
    let place = names.filter(|n| !n.is_empty()).map(|n| n.join(" / "));
    scan.frames.push(Frame::new(Some(indent), Scope::Function));
    if stories.is_empty() {
        return Ok(scan);
    }
    let Some(place) = place else {
        return Err(format!(
            "describe の外のテストは pytest-describe が実行しない: {layer} / {name}"
        ));
    };
    scan.doc = Doc::Before(
        Waiting::Test {
            name: name.to_string(),
            place: format!("{layer} / {place}"),
            stories,
        },
        ends_header(body),
    );
    Ok(scan)
}

/// docstring を閉じたときに、待っていた `def` を describe かテストにする。
fn finish(mut scan: Scan, w: Waiting, lines: &[String], layer: &str) -> Result<Scan, String> {
    let at = format!("{layer} / {}", w.name());
    let what = sentence(lines, &at)?;
    let kind = match w {
        Waiting::Describe { .. } => Kind::PyDescribe,
        Waiting::Test { .. } => Kind::PyTest,
    };
    named(w.name(), &what, kind, &at)?;
    match w {
        Waiting::Describe { indent, .. } => {
            let parent = scan.frames.len() - 1;
            if scan.frames[parent].describes.contains(&what) {
                return Err(format!(
                    "同じ場所に同じ文の describe がある: {layer} / {what}"
                ));
            }
            scan.frames[parent].describes.push(what.clone());
            scan.frames
                .push(Frame::new(Some(indent), Scope::Describe(what)));
        }
        Waiting::Test {
            name,
            place,
            stories,
        } => scan.out.push(Test {
            name,
            what,
            place,
            stories,
        }),
    }
    Ok(scan)
}

/// ディレクトリにある、名前が `prefix` で始まり拡張子が `ext` のファイルを、
/// (層の名前, パス) にして返す。層の名前はファイル名から `prefix` と拡張子を外したもの。
fn layers(dir: &Path, prefix: &str, ext: &str) -> Result<Vec<(String, PathBuf)>, String> {
    Ok(fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .filter_map(|p| {
            let stem = p.file_stem()?.to_string_lossy().into_owned();
            Some((stem.strip_prefix(prefix)?.to_string(), p))
        })
        .collect())
}

/// `dir` の下のファイル。サブディレクトリの中も含める。
fn files_under(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .flat_map(|p| match p.is_dir() {
            true => files_under(&p),
            false => vec![p],
        })
        .collect()
}

/// テストのランナーは実行するのに、このモジュールが読まないファイル。`tests/` の
/// サブディレクトリの `test_*.py` (pytest はサブディレクトリも探す) と、
/// `crates/leani/tests/` のサブディレクトリの `main.rs` (cargo はテストにする)。
fn unread(root: &Path) -> Vec<PathBuf> {
    let subdirs = |dir: PathBuf| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect()
    };
    let py = subdirs(root.join("tests"))
        .into_iter()
        .flat_map(|d| files_under(&d))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("test_") && n.ends_with(".py"))
        });
    let rs = subdirs(root.join("crates/leani/tests"))
        .into_iter()
        .map(|d| d.join("main.rs"))
        .filter(|p| p.is_file());
    py.chain(rs).collect()
}

/// テストを、層の名前の順、ファイル内で出てくる順に返す。テストのランナーが実行するのに
/// 読まないファイルがあればエラーにする。
pub fn collect(root: &Path) -> Result<Vec<Test>, String> {
    if let Some(path) = unread(root).first() {
        return Err(format!(
            "spec が読まないテストのファイル。tests/ か crates/leani/tests/ の直下に置く: {}",
            path.display()
        ));
    }
    let mut files = layers(&root.join("crates/leani/tests"), "", "rs")?;
    files.extend(layers(&root.join("tests"), "test_", "py")?);
    files.sort();
    files
        .iter()
        .map(|(layer, path)| {
            let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            if path.extension().is_some_and(|x| x == "py") {
                return python_tests(&text, layer);
            }
            let file = syn::parse_file(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            let dir = path.parent().unwrap_or(Path::new("."));
            rust_file(&file, layer, dir)
        })
        .collect::<Result<Vec<_>, String>>()
        .map(|v| v.into_iter().flatten().collect())
}

/// 2 回以上出てくる値。出てきた順に 1 回ずつ返す。
fn repeated<'a>(items: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let all: Vec<&str> = items.collect();
    all.iter()
        .enumerate()
        .filter(|&(i, x)| all[..i].iter().filter(|y| *y == x).count() == 1)
        .map(|(_, x)| *x)
        .collect()
}

/// ストーリー `sid` が group `gid` に入るか。`sid` は `gid` の後ろに数字を続けたもの。
/// 前方一致にすると、group が A と AB のときに AB1 が両方に入る。
fn in_group(sid: &str, gid: &str) -> bool {
    sid.strip_prefix(gid)
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// `docs/stories.toml` の中だけで分かる誤り。ID の重複と、どの group にも入らないストーリー。
/// group に入らないストーリーは `docs/spec.md` に出てこないので、テストがあっても気づけない。
fn story_complaints(stories: &Stories) -> Vec<String> {
    let dup_story = repeated(stories.story.iter().map(|s| s.id.as_str()))
        .into_iter()
        .map(|id| format!("story の番号が重複している: {id}"));
    let dup_group = repeated(stories.group.iter().map(|g| g.id.as_str()))
        .into_iter()
        .map(|id| format!("group の番号が重複している: {id}"));
    let orphan = stories
        .story
        .iter()
        .filter(|s| !stories.group.iter().any(|g| in_group(&s.id, &g.id)))
        .map(|s| format!("どの group にも入らない: {}", s.id));
    dup_story.chain(dup_group).chain(orphan).collect()
}

/// 生成を止める理由。`#[story]` の付け忘れ、ストーリー番号の書き間違い、
/// `docs/stories.toml` の誤り、同じ場所の同じ文のテスト。
pub fn complaints(stories: &Stories, tests: &[Test]) -> Vec<String> {
    let built = stories
        .unbuilt
        .iter()
        .filter(|sid| tests.iter().any(|t| t.stories.contains(sid)))
        .map(|sid| format!("unbuilt にあるのにテストがある: {sid}"));
    let places: Vec<String> = tests
        .iter()
        .map(|t| format!("{} / {}", t.place, t.what))
        .collect();
    let same = repeated(places.iter().map(String::as_str))
        .into_iter()
        .map(|p| format!("同じ文のテストがある: {p}"));
    story_complaints(stories)
        .into_iter()
        .chain(built)
        .chain(same)
        .chain(test_complaints(stories, tests))
        .collect()
}

/// テストごとの誤りと、`unbuilt` の番号の書き間違い。
fn test_complaints(stories: &Stories, tests: &[Test]) -> Vec<String> {
    let per_test = tests.iter().flat_map(|t| {
        let missing = t
            .stories
            .is_empty()
            .then(|| format!("story が無い: {} / {}", t.place, t.what));
        let unknown = t
            .stories
            .iter()
            .filter(|sid| !stories.has(sid))
            .map(|sid| format!("docs/stories.toml に無い番号: {sid} ({})", t.what));
        missing.into_iter().chain(unknown)
    });
    let unbuilt = stories
        .unbuilt
        .iter()
        .filter(|sid| !stories.has(sid))
        .map(|sid| format!("unbuilt にあるのに story に無い: {sid}"));
    per_test.chain(unbuilt).collect()
}

// ------------------------------------------------------------------- 組み立て

fn section(stories: &Stories, tests: &[Test], story: &Story) -> String {
    let lines: Vec<String> = tests
        .iter()
        .filter(|t| t.stories.contains(&story.id))
        .map(|t| format!("- {} ({})", t.what, t.place))
        .collect();
    let body = match (lines.is_empty(), stories.unbuilt.contains(&story.id)) {
        (false, _) => lines.join("\n") + "\n",
        (true, true) => UNBUILT.to_string(),
        (true, false) => UNTESTED.to_string(),
    };
    format!("### {} {}\n\n{body}", story.id, story.ja)
}

pub fn render(stories: &Stories, tests: &[Test]) -> Result<String, Vec<String>> {
    let bad = complaints(stories, tests);
    if !bad.is_empty() {
        return Err(bad);
    }
    let head = format!("{HEAD}{}", count(stories.story.len(), tests.len()));
    let groups = stories.group.iter().filter_map(|g| {
        let ids: Vec<&Story> = stories
            .story
            .iter()
            .filter(|s| in_group(&s.id, &g.id))
            .collect();
        if ids.is_empty() {
            None
        } else {
            Some(
                std::iter::once(format!("## {}. {}\n", g.id, g.ja))
                    .chain(ids.iter().map(|s| section(stories, tests, s)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
    });
    Ok(std::iter::once(head)
        .chain(groups)
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `docs/stories.toml` とテストから生成した中身。
pub fn generate(root: &Path) -> Result<String, String> {
    let stories = stories(root)?;
    let tests = collect(root)?;
    render(&stories, &tests).map_err(|bad| bad.join("\n"))
}

/// 生成結果が [`OUT`] のファイルと同じか確かめる。違えば理由を返す。
pub fn check(root: &Path) -> Result<(), String> {
    let want = generate(root)?;
    match fs::read_to_string(root.join(OUT)) {
        Ok(have) if have == want => Ok(()),
        _ => Err(format!("{OUT} が古い: cargo run -p spec")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (場所, 文, 識別子, ストーリー)
    type Row = (String, String, String, Vec<String>);

    /// Rust のソースを読んで、(場所, 文, 識別子, ストーリー) を返す。
    fn rust(text: &str) -> Result<Vec<Row>, String> {
        let file = syn::parse_file(text).unwrap();
        rust_tests(&file.items, "parsing", Path::new(".")).map(|v| {
            v.into_iter()
                .map(|t| (t.place, t.what, t.name, t.stories))
                .collect()
        })
    }

    /// Python のソースを読んで、(場所, 文, 識別子, ストーリー) を返す。
    fn python(text: &str) -> Result<Vec<Row>, String> {
        python_tests(text, "kernel").map(|v| {
            v.into_iter()
                .map(|t| (t.place, t.what, t.name, t.stories))
                .collect()
        })
    }

    fn row(place: &str, what: &str, name: &str, sids: &[&str]) -> Row {
        (
            place.to_string(),
            what.to_string(),
            name.to_string(),
            sids.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn collects_only_functions_with_a_test_attribute_using_the_ja_line() {
        let got = rust(
            r#"
            mod 式の評価 {
                //! ja: 式の評価
                //!
                //! mod の説明。
                fn helper() {}
                /// ja: 単独の式を評価する
                #[story("A1")]
                #[test]
                fn 単独の式を評価する() {}
                /// ja: どう連結しても閉じている
                ///
                /// テストの説明。
                #[story("E2")]
                #[proptest]
                fn どう連結しても閉じている(a: String) {}
            }
            mod common {
                pub fn drive() {}
            }
            "#,
        );
        assert_eq!(
            got.unwrap(),
            [
                row(
                    "parsing / 式の評価",
                    "単独の式を評価する",
                    "単独の式を評価する",
                    &["A1"]
                ),
                row(
                    "parsing / 式の評価",
                    "どう連結しても閉じている",
                    "どう連結しても閉じている",
                    &["E2"]
                ),
            ]
        );
    }

    #[test]
    fn reads_the_mod_text_only_from_the_inner_doc() {
        let got = rust(
            r#"
            /// ja: 外の文
            mod 中の文 {
                //! ja: 中の文
                /// ja: 評価する
                #[story("A1")]
                #[test]
                fn 評価する() {}
            }
            "#,
        );
        assert_eq!(
            got.unwrap(),
            [row("parsing / 中の文", "評価する", "評価する", &["A1"])]
        );
    }

    #[test]
    fn rejects_a_missing_or_repeated_ja_line_or_a_continuation_line() {
        for doc in [
            "",
            "/// 評価する",
            "/// ja: 評価する\n/// ja: 評価する",
            "/// ja:",
        ] {
            let text = format!(
                "mod 式 {{ //! ja: 式\n{doc}\n#[story(\"A1\")] #[test] fn 評価する() {{}} }}"
            );
            assert!(rust(&text).is_err(), "{doc}");
        }
        let continued =
            "mod 式 { //! ja: 式\n/// ja: 評価\n/// する\n#[story(\"A1\")] #[test] fn 評価() {} }";
        let got = rust(continued);
        assert!(
            got.as_ref().is_err_and(|e| e.contains("続きがある")),
            "{got:?}"
        );
        let no_mod_doc = "mod m { /// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {} }";
        assert!(rust(no_mod_doc).is_err());
    }

    #[test]
    fn rejects_two_mods_with_the_same_text_in_one_mod() {
        let text = r#"
            mod 式 { //! ja: 式
                /// ja: 評価する
                #[story("A1")] #[test] fn 評価する() {} }
            mod 式 { //! ja: 式
                /// ja: 表示する
                #[story("A1")] #[test] fn 表示する() {} }
        "#;
        assert!(rust(text).is_err());
    }

    #[test]
    fn reads_functions_with_story_inside_describe_using_the_docstring() {
        let text = r#"
def describe_セルの実行():
    """
    ja: セルの実行
    """

    @story("J1", "E3")
    @pytest.mark.usefixtures("place")
    def q_は何もしない(kernel):
        """
        ja: :q は何もしない

        テストの説明。
        """
        pass

    @pytest.fixture
    def helper():
        pass

    def other():
        pass

def describe_カーネルの登録():
    """
    ja: カーネルの登録
    """
    # コメント

    @story("J1")
    @pytest.mark.parametrize(
        "exc",
        [1, 2],
    )
    def 複数行の引数(
        tmp_path,
        exc,
    ):
        # 引数のあとのコメント
        """
        ja: 複数行の引数
        """
        pass
"#;
        assert_eq!(
            python(text).unwrap(),
            [
                row(
                    "kernel / セルの実行",
                    ":q は何もしない",
                    "q_は何もしない",
                    &["J1", "E3"]
                ),
                row(
                    "kernel / カーネルの登録",
                    "複数行の引数",
                    "複数行の引数",
                    &["J1"]
                ),
            ]
        );
    }

    #[test]
    fn rejects_a_def_before_the_docstring_or_a_docstring_without_ja() {
        let before = "def describe_セル():\n    @story(\"J1\")\n    def 文(kernel):\n        \"\"\"\n        ja: 文\n        \"\"\"\n";
        assert!(python(before).is_err());
        let test = "def describe_セル():\n    \"\"\"\n    ja: セル\n    \"\"\"\n    @story(\"J1\")\n    def 文(kernel):\n        pass\n";
        assert!(python(test).is_err());
        let no_ja = "def describe_セル():\n    \"\"\"\n    セル\n    \"\"\"\n";
        assert!(python(no_ja).is_err());
        let open = "def describe_セル():\n    \"\"\"\n    ja: セル\n";
        assert!(python(open).is_err());
    }

    #[test]
    fn rejects_two_defs_with_the_same_name_in_one_scope() {
        let doc = |ja: &str, pad: &str| format!("{pad}\"\"\"\n{pad}ja: {ja}\n{pad}\"\"\"\n");
        let test = |name: &str, ja: &str| {
            format!(
                "    @story(\"J1\")\n    def {name}(kernel):\n{}",
                doc(ja, "        ")
            )
        };
        let fixture = "    @pytest.fixture\n    def 前():\n        pass\n";
        let head = format!("def describe_セル():\n{}", doc("セル", "    "));
        for body in [
            format!("{}{}", test("前", "前"), test("前", "前。")),
            format!("{}{fixture}", test("前", "前")),
        ] {
            assert!(python(&format!("{head}{body}")).is_err(), "{body}");
        }
        let same_describe = format!("{head}{}{head}{}", test("前", "前"), test("後ろ", "後ろ"));
        assert!(python(&same_describe).is_err());
        let other_scope = format!(
            "{head}{}    def helper():\n        pass\n{}",
            test("前", "前"),
            "    def other():\n        def helper():\n            pass\n"
        );
        assert!(python(&other_scope).is_ok());
    }

    #[test]
    fn skips_defs_inside_triple_quoted_strings() {
        let text = r#"
def helper():
    """1 行で閉じる docstring。"""

def describe_セルの実行():
    """
    ja: セルの実行
    """

    @story("J1")
    def 前のセルの宣言を使える(kernel):
        """
        ja: 前のセルの宣言を使える
        """
        cell = """\
def fib : Nat → Nat
  | 0 => 0"""
        pass

    @story("J2")
    async def 後ろのテスト(kernel):
        """
        ja: 後ろのテスト
        """
        pass
"#;
        assert_eq!(
            python(text).unwrap(),
            [
                row(
                    "kernel / セルの実行",
                    "前のセルの宣言を使える",
                    "前のセルの宣言を使える",
                    &["J1"]
                ),
                row(
                    "kernel / セルの実行",
                    "後ろのテスト",
                    "後ろのテスト",
                    &["J2"]
                ),
            ]
        );
    }

    #[test]
    fn rejects_a_function_with_story_but_no_test_attribute() {
        let text = "mod 式 { //! ja: 式\n/// ja: 評価する\n#[story(\"A1\")] fn 評価する() {} }";
        assert!(rust(text).is_err());
    }

    #[test]
    fn lists_nested_mods_from_the_outer_text() {
        let text = r#"
            mod 外側 {
                //! ja: 外側
                mod 内側 {
                    //! ja: 内側
                    /// ja: 評価する
                    #[story("A1")]
                    #[test]
                    fn 評価する() {}
                }
            }
        "#;
        let got: Vec<String> = rust(text).unwrap().into_iter().map(|t| t.0).collect();
        assert_eq!(got, ["parsing / 外側 / 内側"]);
    }

    /// describe とテスト 2 件。`body` は 1 件目のテストの本文。
    fn two_tests(body: &str) -> String {
        format!(
            "def describe_セル():\n    \"\"\"\n    ja: セル\n    \"\"\"\n\n    @story(\"J1\")\n    def 前のテスト(kernel):\n        \"\"\"\n        ja: 前のテスト\n        \"\"\"\n{body}\n\n    @story(\"J2\")\n    def 後ろのテスト(kernel):\n        \"\"\"\n        ja: 後ろのテスト\n        \"\"\"\n        pass\n"
        )
    }

    fn whats(text: &str) -> Vec<String> {
        python(text).unwrap().into_iter().map(|t| t.1).collect()
    }

    #[test]
    fn does_not_open_a_string_at_triple_quotes_in_a_comment() {
        let text = two_tests("        # 次の \"\"\" は文字列ではない\n        pass");
        assert_eq!(whats(&text), ["前のテスト", "後ろのテスト"]);
    }

    #[test]
    fn rejects_story_outside_describe_or_inside_a_class() {
        let doc = "    \"\"\"\n    ja: セル\n    \"\"\"\n";
        let top = format!("@story(\"J1\")\ndef 文(kernel):\n{doc}");
        assert!(python(&top).is_err());
        let class = format!(
            "def describe_セル():\n{doc}    class TestX:\n        @story(\"J1\")\n        def 文(self):\n            \"\"\"\n            ja: 文\n            \"\"\"\n"
        );
        assert!(python(&class).is_err());
    }

    #[test]
    fn rejects_story_written_over_several_lines() {
        for story in [
            "    @story(\n        \"J1\",\n    )\n",
            "    @story(\"J1\",\n           \"E3\")\n",
        ] {
            let text = format!(
                "def describe_セル():\n    \"\"\"\n    ja: セル\n    \"\"\"\n{story}    def 実行する(kernel):\n        \"\"\"\n        ja: 実行する\n        \"\"\"\n"
            );
            assert!(python(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn does_not_open_a_string_at_triple_quotes_in_a_plain_string() {
        let text = two_tests(
            "        src = 'x = \"\"\"'\n        code = \"theorem h''' : True := trivial\"\n        doc = \"\"\"閉じる\"\"\" + \"\"\"\n続く\"\"\"\n        pass",
        );
        assert_eq!(whats(&text), ["前のテスト", "後ろのテスト"]);
    }

    #[test]
    fn lists_nested_describes_from_the_outer_text() {
        let text = r#"
def describe_外側a():
    """
    ja: 外側A
    """
    def describe_共通():
        """
        ja: 共通
        """
        @story("J1")
        def 同じ文(kernel):
            """
            ja: 同じ文
            """
            pass

def describe_外側b():
    """
    ja: 外側B
    """
    def describe_共通():
        """
        ja: 共通
        """
        @story("J1")
        def 同じ文(kernel):
            """
            ja: 同じ文
            """
            pass
"#;
        let got: Vec<String> = python(text).unwrap().into_iter().map(|t| t.0).collect();
        assert_eq!(got, ["kernel / 外側A / 共通", "kernel / 外側B / 共通"]);
    }

    /// テストごとの一時ディレクトリ。`files` の (パス, 中身) を書いておく。
    fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spec-{}-{name}", std::process::id()));
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn reads_tests_of_a_file_mod_using_the_doc_of_that_file() {
        let test = "/// ja: 評価する\n#[story(\"A1\")]\n#[test]\nfn 評価する() {}\n";
        let dir = scratch(
            "mod",
            &[
                ("外.rs", "//! ja: 外\nmod 内;\n"),
                ("外/内.rs", &format!("//! ja: 内\n{test}")),
                ("共通/mod.rs", "//! ja: 共通\nmod 下;\n"),
                ("共通/下.rs", &format!("//! ja: 下\n{test}")),
            ],
        );
        let file = syn::parse_file("mod 外;\nmod 共通;\n").unwrap();
        let got = rust_tests(&file.items, "parsing", &dir)
            .map(|v| v.into_iter().map(|t| t.place).collect::<Vec<_>>());
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got.unwrap(), ["parsing / 外 / 内", "parsing / 共通 / 下"]);
    }

    #[test]
    fn rejects_a_file_with_cfg_at_the_top() {
        let test = "/// ja: 評価する\n#[story(\"A1\")]\n#[test]\nfn 評価する() {}\n";
        let top = syn::parse_file(&format!("#![cfg(unix)]\n{test}")).unwrap();
        assert!(rust_file(&top, "parsing", Path::new(".")).is_err());

        let dir = scratch(
            "cfg",
            &[("outer.rs", &format!("#![cfg(unix)]\n//! ja: 外\n{test}"))],
        );
        let file = syn::parse_file("mod 外;\n").unwrap();
        let got = rust_tests(&file.items, "parsing", &dir);
        fs::remove_dir_all(&dir).unwrap();
        assert!(got.is_err());
    }

    #[test]
    fn rejects_tests_that_may_not_run_or_cannot_be_read() {
        let dir = std::env::temp_dir();
        for text in [
            "proptest! { #[test] fn t(a in 0..1) {} }",
            "/// ja: 評価する\n#[story(\"A1\")] #[test] #[ignore] fn 評価する() {}",
            "/// ja: 評価する\n#[story(\"A1\")] #[test] #[cfg(unix)] fn 評価する() {}",
            "/// ja: 評価する\n#[story(\"A1\")] #[test] #[cfg_attr(unix, ignore)] fn 評価する() {}",
            "/// ja: 評価する\n#[story(\"A1\")] #[test] #[core::prelude::v1::ignore] fn 評価する() {}",
            "#[cfg(unix)] mod 式 { //! ja: 式\n/// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {} }",
            "mod missing;",
        ] {
            let file = syn::parse_file(text).unwrap();
            assert!(rust_tests(&file.items, "parsing", &dir).is_err(), "{text}");
        }
    }

    #[test]
    fn finds_errors_in_stories_toml_and_tests_with_the_same_text() {
        let stories: Stories = toml::from_str(
            r#"
unbuilt = ["A2"]
[[group]]
id = "A"
ja = "式"
[[group]]
id = "A"
ja = "式"
[[story]]
id = "A1"
ja = "a"
[[story]]
id = "A1"
ja = "a"
[[story]]
id = "A2"
ja = "b"
[[story]]
id = "Z1"
ja = "z"
"#,
        )
        .unwrap();
        let test = |what: &str, sid: &str| Test {
            name: "t".to_string(),
            what: what.to_string(),
            place: "kernel / 補完".to_string(),
            stories: vec![sid.to_string()],
        };
        let tests = [test("同じ", "A1"), test("同じ", "A1"), test("別", "A2")];
        assert_eq!(
            complaints(&stories, &tests),
            [
                "story の番号が重複している: A1",
                "group の番号が重複している: A",
                "どの group にも入らない: Z1",
                "unbuilt にあるのにテストがある: A2",
                "同じ文のテストがある: kernel / 補完 / 同じ",
            ]
        );
    }

    #[test]
    fn reads_the_text_and_place() {
        let got = rust(
            "mod 式 {\n//! ja: 式\n/// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {} }",
        );
        assert_eq!(
            got.unwrap(),
            [row("parsing / 式", "評価する", "評価する", &["A1"])]
        );
    }

    #[test]
    fn rejects_an_en_line_or_a_backslash() {
        for doc in [
            "/// ja: 評価する\n/// en: Evaluates",
            "/// en: Evaluates\n/// ja: 評価する",
            "/// ja: 評価する\n/// EN: Evaluates",
            "/// ja: 評価する\n/// En: Evaluates",
        ] {
            let text = format!(
                "mod 式 {{ //! ja: 式\n{doc}\n#[story(\"A1\")] #[test] fn 評価する() {{}} }}"
            );
            let got = rust(&text);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("en: の行")),
                "{doc}: {got:?}"
            );
        }
        let backslash = "mod 式 { //! ja: 式\n/// ja: to の略記 \\to\n#[story(\"A1\")] #[test] fn to_の略記_to() {} }";
        let got = rust(backslash);
        assert!(
            got.as_ref().is_err_and(|e| e.contains("\\ がある")),
            "{got:?}"
        );
        let mod_en = "mod 式 { //! ja: 式\n//! en: Expr\n/// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {} }";
        assert!(rust(mod_en).is_err());
        let py_en = "def describe_セル():\n    \"\"\"\n    ja: セル\n    en: Cell\n    \"\"\"\n";
        assert!(python(py_en).is_err());
    }

    #[test]
    fn rejects_an_unknown_key_in_stories() {
        let got = toml::from_str::<Stories>("unbuilt = []\ngroup = []\nstory = []\nen = \"x\"\n");
        assert!(got.is_err());
    }

    /// group 1 つ、ストーリー 2 件 (1 件は unbuilt) と、テスト 1 件。
    fn small() -> (Stories, Vec<Test>) {
        let stories: Stories = toml::from_str(
            r#"
unbuilt = ["A2"]
[[group]]
id = "A"
ja = "式を試す"
[[story]]
id = "A1"
ja = "値を知りたい"
[[story]]
id = "A2"
ja = "時間を知りたい"
[[story]]
id = "A3"
ja = "型を知りたい"
"#,
        )
        .unwrap();
        let tests = vec![Test {
            name: "t".to_string(),
            what: "式を評価すると値を表示する".to_string(),
            place: "parsing / 評価".to_string(),
            stories: vec!["A1".to_string()],
        }];
        (stories, tests)
    }

    #[test]
    fn renders_stories_with_their_tests() {
        let (stories, tests) = small();
        let got = render(&stories, &tests).unwrap();
        assert!(got.starts_with("<!-- crates/spec が"), "{got}");
        assert!(got.contains("ストーリー 3 件、テスト 1 件。"), "{got}");
        for line in [
            "## A. 式を試す\n",
            "### A1 値を知りたい\n\n- 式を評価すると値を表示する (parsing / 評価)\n",
            "### A2 時間を知りたい\n\nまだ作っていない。\n",
            "### A3 型を知りたい\n\n**確かめているテストが無い。**\n",
        ] {
            assert!(got.contains(line), "{line}\n---\n{got}");
        }
    }

    #[test]
    fn check_reports_the_outdated_file() {
        let test = "/// ja: 評価する\n#[story(\"A1\")]\n#[test]\nfn 評価する() {}\n";
        let stories = "unbuilt = []\n[[group]]\nid = \"A\"\nja = \"式\"\n[[story]]\nid = \"A1\"\nja = \"値\"\n";
        let dir = scratch(
            "check",
            &[
                ("docs/stories.toml", stories),
                ("crates/leani/tests/parsing.rs", test),
                ("tests/conftest.py", ""),
            ],
        );
        let fresh = generate(&dir).unwrap();
        fs::write(dir.join(OUT), fresh).unwrap();
        let ok = check(&dir);
        fs::write(dir.join(OUT), "old").unwrap();
        let got = (ok, check(&dir));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            got,
            (
                Ok(()),
                Err("docs/spec.md が古い: cargo run -p spec".to_string())
            )
        );
    }

    #[test]
    fn makes_identifiers_from_the_ja_line() {
        assert_eq!(
            ident("証明モードで :help を実行すると、ヘルプを表示する"),
            "証明モードで_help_を実行すると_ヘルプを表示する"
        );
        assert_eq!(ident("`A-b` を (x) と判定する"), "a_b_を_x_と判定する");
        assert_eq!(ident("ε_x… と ← を読む"), "ε_x_と_を読む");
        assert_eq!(ident("前・後と前･後を読む"), "前_後と前_後を読む");
    }

    #[test]
    fn rejects_names_that_differ_from_the_ja_line() {
        let rust_ok =
            "mod 式 { //! ja: 式\n/// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {} }";
        assert!(rust(rust_ok).is_ok());
        for text in [
            rust_ok.replace("fn 評価する", "fn 評価"),
            rust_ok.replace("mod 式", "mod m"),
        ] {
            assert!(rust(&text).is_err(), "{text}");
        }
        let py_ok = "def describe_セル():\n    \"\"\"\n    ja: セル\n    \"\"\"\n    @story(\"J1\")\n    def 実行する(kernel):\n        \"\"\"\n        ja: 実行する\n        \"\"\"\n";
        assert!(python(py_ok).is_ok());
        for text in [
            py_ok.replace("def 実行する", "def 実行"),
            py_ok.replace("describe_セル", "describe_セルの"),
        ] {
            assert!(python(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn rejects_ja_lines_that_make_unusable_names() {
        for (name, ja, kind) in [
            ("_2_つのテスト", "2 つのテスト", Kind::RustTest),
            ("type", "Type", Kind::RustTest),
            ("pass", "Pass", Kind::PyTest),
            ("spec", "Spec", Kind::RustMod),
            ("describes_セル", "Describes セル", Kind::PyTest),
            ("ｶﾅ", "ｶﾅ", Kind::PyTest),
            ("ﬁ", "ﬁ", Kind::RustTest),
        ] {
            let got = named(name, ja, kind, "at");
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("ja: の文を書き直す")),
                "{ja}: {got:?}"
            );
        }
        for (name, ja, kind) in [
            ("spec", "Spec", Kind::RustTest),
            ("describes_セル", "Describes セル", Kind::RustTest),
            ("describe_type", "Type", Kind::PyDescribe),
            ("証明モード", "証明モード", Kind::RustTest),
        ] {
            assert_eq!(named(name, ja, kind, "at"), Ok(()), "{ja}");
        }
    }

    /// describe 1 つの中に `body` を書いた Python のテストのファイル。
    fn in_describe(body: &str) -> String {
        format!("def describe_セル():\n    \"\"\"\n    ja: セル\n    \"\"\"\n\n{body}")
    }

    /// describe の直下に置くテスト 1 件。`deco` はテストの前に書くデコレータの行。
    fn py_test(deco: &str) -> String {
        format!(
            "{deco}    @story(\"J1\")\n    def 実行する(kernel):\n        \"\"\"\n        ja: 実行する\n        \"\"\"\n        pass\n"
        )
    }

    #[test]
    fn rejects_python_tests_that_pytest_may_skip() {
        assert!(python(&in_describe(&py_test(""))).is_ok());
        for deco in [
            "    @pytest.mark.skip\n",
            "    @pytest.mark.skipif(sys.platform == \"win32\", reason=\"x\")\n",
            "    @pytest.mark.xfail\n",
        ] {
            let text = in_describe(&py_test(deco));
            let got = python(&text);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("実行されないことがある")),
                "{deco}: {got:?}"
            );
        }
        let module = format!(
            "pytestmark = pytest.mark.slow\n{}",
            in_describe(&py_test(""))
        );
        assert!(python(&module).is_err());
        let param = in_describe(&format!(
            "    @pytest.mark.parametrize(\"x\", [pytest.param(1, marks=pytest.mark.skip)])\n{}",
            py_test("")
        ));
        assert!(python(&param).is_err());
        for skip in [
            "pytest.importorskip(\"jupyter_client\")\n".to_string(),
            "client = pytest.importorskip(\"jupyter_client\")  # 無ければ飛ばす\n".to_string(),
            "if sys.platform == \"win32\":\n    pytest.skip(\"x\", allow_module_level=True)\n"
                .to_string(),
        ] {
            let text = format!("{skip}{}", in_describe(&py_test("")));
            let got = python(&text);
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("実行されないことがある")),
                "{skip}: {got:?}"
            );
        }
        let describe = in_describe(&format!("    pytest.skip(\"x\")\n{}", py_test("")));
        assert!(python(&describe).is_err(), "{describe}");
        let in_test =
            in_describe(&py_test("").replace("        pass\n", "        pytest.skip()\n"));
        assert!(python(&in_test).is_ok(), "{in_test}");
    }

    #[test]
    fn rejects_a_return_in_a_python_describe() {
        for before in [
            "    return\n",
            "    if x:\n        return None  # 早く終わる\n",
        ] {
            let text = in_describe(&format!("{before}{}", py_test("")));
            let got = python(&text);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("return を書かない")),
                "{before}: {got:?}"
            );
        }
        let in_test = in_describe(&py_test("").replace("        pass\n", "        return\n"));
        assert!(python(&in_test).is_ok(), "{in_test}");
    }

    #[test]
    fn rejects_python_tests_and_describes_under_if_for_or_with() {
        let test = py_test("")
            .replace("\n    ", "\n        ")
            .replacen("    @", "        @", 1);
        for block in [
            "    if sys.platform == \"linux\":\n",
            "    for _ in range(1):\n",
            "    with x:\n",
        ] {
            let text = in_describe(&format!("{block}{test}"));
            assert!(python(&text).is_err(), "{text}");
        }
        let describe = format!(
            "if False:\n{}",
            in_describe(&py_test(""))
                .lines()
                .map(|l| format!("    {l}\n"))
                .collect::<String>()
        );
        assert!(python(&describe).is_err(), "{describe}");
        let inside = in_describe(&py_test("").replace(
            "        pass\n",
            "        if kernel:\n            pass\n        with kernel:\n            pass\n",
        ));
        assert!(python(&inside).is_ok(), "{inside}");
    }

    #[test]
    fn rejects_python_names_that_are_deleted_or_assigned_again() {
        for after in [
            "    del 実行する\n",
            "    実行する = None\n",
            "    実行する: object = None\n",
            "    del 実行する  # 前のテスト\n",
            "    if x:\n        del 実行する\n",
            "    for _ in []:\n        実行する = None\n",
        ] {
            let text = in_describe(&format!("{}{after}", py_test("")));
            assert!(python(&text).is_err(), "{after}");
        }
        let top = format!("{}del describe_セル\n", in_describe(&py_test("")));
        assert!(python(&top).is_err());
        let ok = in_describe(&py_test("").replace(
            "        pass\n",
            "        実行する = 1\n        f(実行する=1)\n",
        ));
        assert!(python(&ok).is_ok(), "{ok}");
    }

    #[test]
    fn rejects_story_on_a_fixture_or_an_unreadable_story() {
        for deco in [
            "    @pytest.fixture\n",
            "    @pytest.fixture(autouse=True)\n",
        ] {
            let after = in_describe(&py_test(deco));
            assert!(python(&after).is_err(), "{after}");
            let before = in_describe(&py_test("").replacen(
                "    def 実行する",
                &format!("{deco}    def 実行する"),
                1,
            ));
            assert!(python(&before).is_err(), "{before}");
        }
        for story in [
            "@story('J1')",
            "@story(J1)",
            "@stories.story(\"J1\")",
            "@story(\"J1\"  # )",
        ] {
            let text = in_describe(&py_test("").replace("@story(\"J1\")", story));
            assert!(python(&text).is_err(), "{story}");
        }
    }

    #[test]
    fn rejects_a_python_docstring_that_is_not_right_after_the_def() {
        for body in [
            "        x = 1\n        \"\"\"\n        ja: 実行する\n        \"\"\"\n",
            "        \"\"\"ja: 実行する\"\"\"\n",
            "        \"\"\"\n        ja: 実行する\"\"\"\n",
        ] {
            let text = in_describe(&format!(
                "    @story(\"J1\")\n    def 実行する(kernel):\n{body}        pass\n"
            ));
            let got = python(&text);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("\"\"\" だけの行")),
                "{body}: {got:?}"
            );
        }
    }

    #[test]
    fn rejects_an_unclosed_triple_quoted_string() {
        let text = format!("{}x = \"\"\"\n", in_describe(&py_test("")));
        let got = python(&text);
        assert!(
            got.as_ref().is_err_and(|e| e.contains("閉じていない")),
            "{got:?}"
        );
    }

    #[test]
    fn reads_a_story_line_with_a_comment() {
        let text =
            in_describe(&py_test("").replace("@story(\"J1\")", "@story(\"J1\", \"J2\")  # (メモ)"));
        let got = python(&text).unwrap();
        assert_eq!(got[0].3, ["J1", "J2"], "{got:?}");
    }

    #[test]
    fn rejects_test_files_that_spec_does_not_read() {
        let test = "/// ja: 評価する\n#[story(\"A1\")]\n#[test]\nfn 評価する() {}\n";
        let stories = "unbuilt = []\n[[group]]\nid = \"A\"\nja = \"式\"\n[[story]]\nid = \"A1\"\nja = \"値\"\n";
        let base = [
            ("docs/stories.toml", stories),
            ("crates/leani/tests/parsing.rs", test),
            ("crates/leani/tests/common/mod.rs", ""),
            ("tests/conftest.py", ""),
            ("tests/stories.py", ""),
        ];
        let ok = scratch("unread-ok", &base);
        let got = collect(&ok);
        fs::remove_dir_all(&ok).unwrap();
        assert!(got.is_ok(), "{got:?}", got = got.err());
        for (i, extra) in [
            "tests/sub/test_more.py",
            "crates/leani/tests/dirtest/main.rs",
        ]
        .iter()
        .enumerate()
        {
            let files: Vec<(&str, &str)> = base.iter().copied().chain([(*extra, "")]).collect();
            let dir = scratch(&format!("unread-{i}"), &files);
            let got = collect(&dir);
            fs::remove_dir_all(&dir).unwrap();
            assert!(got.is_err(), "{extra}");
        }
    }

    #[test]
    fn rejects_story_ids_that_are_not_strings() {
        for attr in ["#[story(A1)]", "#[story(\"A1\", B2)]"] {
            let text = format!(
                "mod 式 {{ //! ja: 式\n/// ja: 評価する\n{attr} #[test] fn 評価する() {{}} }}"
            );
            let got = rust(&text);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("#[story")),
                "{attr}: {got:?}"
            );
        }
    }

    #[test]
    fn puts_each_story_only_in_the_group_whose_id_is_followed_by_digits() {
        let stories: Stories = toml::from_str(
            r#"
unbuilt = []
[[group]]
id = "A"
ja = "式"
[[group]]
id = "AB"
ja = "別"
[[story]]
id = "A1"
ja = "値"
[[story]]
id = "AB1"
ja = "別の値"
[[story]]
id = "AX"
ja = "番号が無い"
"#,
        )
        .unwrap();
        assert_eq!(story_complaints(&stories), ["どの group にも入らない: AX"]);
        let fine = Stories {
            story: stories.story.into_iter().filter(|s| s.id != "AX").collect(),
            ..stories
        };
        let got = render(&fine, &[]).unwrap();
        assert_eq!(got.matches("### AB1").count(), 1, "{got}");
        assert_eq!(got.matches("### A1").count(), 1, "{got}");
    }

    #[test]
    fn rejects_control_characters_in_the_texts() {
        for doc in ["/// ja: 評価\tする", "/// ja: 評価する\u{7f}"] {
            let text = format!(
                "mod 式 {{ //! ja: 式\n{doc}\n#[story(\"A1\")] #[test] fn 評価する() {{}} }}"
            );
            assert!(rust(&text).is_err(), "{doc}");
        }
    }

    #[test]
    fn places_a_test_outside_any_mod_at_the_layer() {
        let got = rust("/// ja: 評価する\n#[story(\"A1\")] #[test] fn 評価する() {}");
        assert_eq!(
            got.unwrap(),
            [row("parsing", "評価する", "評価する", &["A1"])]
        );
    }

    #[test]
    fn lists_every_crate_that_the_tests_can_use() {
        let path = root().join("crates/leani/Cargo.toml");
        let manifest: toml::Table = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let deps = ["dependencies", "dev-dependencies"]
            .iter()
            .filter_map(|k| manifest.get(*k).and_then(toml::Value::as_table))
            .flat_map(|t| t.keys().map(|k| k.replace('-', "_")));
        for name in deps.chain(["leani".to_string(), "std".to_string()]) {
            assert!(CRATES.contains(&name.as_str()), "{name}");
        }
    }
}
