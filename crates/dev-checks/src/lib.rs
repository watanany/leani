//! leani の開発の手順から外れたことを、Claude Code の hook で AI に知らせる。
//!
//! 知らせるのは次の 3 つである。どれも AI を止めるためではなく、手順に戻ってもらうための
//! ものである。理由があれば、AI はそのまま続けてよい (docs/decisions.md の
//! 「不採用: hook で開発の手順を強制する」)。
//!
//! - `main-rs` か `main` の上で、直接ファイルを変えている
//! - テストを変えずに、コードを変えている
//! - `docs/spec.md` がテストと合っていない (Stop の hook と `status` だけで確かめる)
//!
//! | サブコマンド             | 使う所                                                                                                  |
//! |--------------------------|---------------------------------------------------------------------------------------------------------|
//! | `post-edit`              | PostToolUse の hook (Edit と Write)。変えたファイルに関係する知らせを返す                               |
//! | `stop`                   | Stop の hook。知らせがあれば、AI が終わる前に 1 回だけ止めて、知らせを読ませる                          |
//! | `status`                 | `just status` とスキル。今の知らせを、人が読む形で出す                                                  |
//! | `test-texts`             | スキル leani-test-text。`main-rs` から足したテストの文を出し、`test-texts.txt` にも書く                 |
//! | `base`                   | `just finish`。枝を切る元の枝 ([`BASE`]) の名前を出す                                                   |
//! | `can-start <名前>`       | `just start`。枝を切ってよいかを確かめる ([`can_start`])                                                |
//! | `can-finish [--head X]`  | `just finish`。merge してよいかを確かめる ([`can_finish`] と [`bad_subjects`])                          |
//! | `after-finish <前> <後>` | `just finish`。merge で変わったファイルを見て、インストールし直しを頼む                                 |
//! | `test-texts-check`       | スキル leani-test-text。AI の判断 (`test-texts.json`) を確かめる ([`check_test_texts`])                 |
//! | `lint-ja <ファイル…>`    | `just lint-ja`。yomiyasu の lint を動かし、決まりと食い違う指摘を外す ([`kept_findings`])               |
//! | `test-texts-lint`        | スキル leani-test-text。足した `ja:` の文を yomiyasu の lint にかける                                   |
//!
//! 1 つのセッションの中では、同じ知らせを hook ごとに 1 回だけ返す。hook の入力と応答は
//! [`STATE`] の `log.jsonl` に残す。
//!
//! `base` から `after-finish` までは読むだけで、枝を切ること、merge すること、枝を消すことは
//! `justfile` のレシピが行う。確認に通らなければ、理由を出して 1 で終わる。

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// 枝を切る元の枝。Rust 版は `main-rs` に集めている。
pub const BASE: &str = "main-rs";

/// この上で直接ファイルを変えると知らせる枝。
pub const BASES: &[&str] = &["main-rs", "main"];

/// hook のログと、セッションごとに返した知らせを置くディレクトリ (リポジトリの直下から)。
pub const STATE: &str = "target/dev-checks";

/// 作業ツリーの状態。
#[derive(Debug, PartialEq)]
pub struct Tree {
    /// 今の枝の名前。
    pub branch: String,
    /// [`BASE`] から変えたファイル (commit したものと、していないものと、untracked のもの)。
    pub changed: Vec<String>,
}

/// 開発の手順から外れていることの知らせ。
#[derive(Debug, PartialEq)]
pub enum Notice {
    OnBase { branch: String },
    CodeWithoutTest,
    SpecStale(String),
}

impl Notice {
    /// 同じ知らせを 2 回返さないために使う名前。
    pub fn key(&self) -> String {
        match self {
            Notice::OnBase { .. } => "on-base".to_string(),
            Notice::CodeWithoutTest => "code-without-test".to_string(),
            Notice::SpecStale(_) => "spec-stale".to_string(),
        }
    }

    /// AI に読ませる文。
    pub fn text(&self) -> String {
        match self {
            Notice::OnBase { branch } => format!(
                "{branch} の上で直接ファイルを変えている。docs/development.md の「作業の流れ」のとおり、\
                 `just start <枝の名前>` で枝を切ってから作業する。"
            ),
            Notice::CodeWithoutTest => "コードを変えたが、テスト (crates/leani/tests/ と tests/) を変えていない。\
                 動作を変えるときは、ストーリー、テスト、実装の順に書く (docs/development.md の「作業の流れ」)。\
                 動作を変えないリファクタリングなら、このまま続けてよい。"
                .to_string(),
            Notice::SpecStale(why) => format!(
                "docs/spec.md がテストと合っていないか、`crates/spec` がテストを読めない。\
                 理由がテストの書き方なら直してから、`cargo run -p spec` で生成し直す ({})。",
                why.lines().collect::<Vec<_>>().join(" / ")
            ),
        }
    }

    /// path のファイルを変えたときに返す知らせか。
    pub fn about(&self, path: &str) -> bool {
        match self {
            Notice::OnBase { .. } => counts(path),
            Notice::CodeWithoutTest => is_code(path),
            Notice::SpecStale(_) => false,
        }
    }
}

/// 知らせの対象にするファイルか。`.` で始まるファイル (`.envrc` や `.claude/`) と、
/// リポジトリの外のファイルは対象にしない。
fn counts(path: &str) -> bool {
    !(path.is_empty() || path.starts_with('.') || path.starts_with('/'))
}

/// テストを変えたかを確かめる対象のコードか。`crates/spec` と `crates/story` は単体テストを
/// crate の中に持ち、パスからはテストを変えたかが分からないので、含めない。
fn is_code(path: &str) -> bool {
    let in_crate = path.starts_with("crates/")
        && path.contains("/src/")
        && !IN_CRATE_TESTS.iter().any(|dir| path.starts_with(dir));
    in_crate || path.starts_with("src/leani/")
}

const IN_CRATE_TESTS: &[&str] = &["crates/spec/", "crates/story/"];

fn is_test(path: &str) -> bool {
    path.starts_with("crates/leani/tests/") || path.starts_with("tests/")
}

/// 作業ツリーから作る知らせ。`docs/spec.md` は確かめない ([`all`] で確かめる)。
pub fn notices(tree: &Tree) -> Vec<Notice> {
    let counted: Vec<&String> = tree.changed.iter().filter(|path| counts(path)).collect();
    let branch = match detached(&tree.branch) {
        true => Some("detached HEAD".to_string()),
        false if BASES.contains(&tree.branch.as_str()) => Some(tree.branch.clone()),
        false => None,
    };
    let on_base = match (branch, counted.is_empty()) {
        (Some(branch), false) => vec![Notice::OnBase { branch }],
        _ => vec![],
    };
    let untested = match counted.iter().any(|path| is_code(path))
        && !counted.iter().any(|path| is_test(path))
    {
        true => vec![Notice::CodeWithoutTest],
        false => vec![],
    };
    on_base.into_iter().chain(untested).collect()
}

/// 枝の名前が detached HEAD を表すか。`git branch --show-current` は空の文字列を、
/// `git rev-parse --abbrev-ref HEAD` は `HEAD` を返す。
fn detached(branch: &str) -> bool {
    matches!(branch, "" | "HEAD")
}

/// 今の枝が branch のときに、[`BASE`] から枝を切ってよいか。`git switch -c` は commit していない
/// 変更を新しい枝に持っていくので、変更があっても通す。
pub fn can_start(branch: &str) -> Result<(), String> {
    match branch {
        b if detached(b) => Err(format!(
            "detached HEAD の上にいる。`git switch {BASE}` してから `just start` する。"
        )),
        BASE => Ok(()),
        b if BASES.contains(&b) => Err(format!(
            "{b} の上にいる。`git switch {BASE}` してから `just start` する。"
        )),
        b => Err(format!(
            "既に枝 {b} の上にいる。枝を切らずに、そのまま続ける。"
        )),
    }
}

/// merge する前の作業ツリーの状態。
#[derive(Debug, PartialEq)]
pub struct Finish {
    /// 今の枝の名前。detached HEAD なら空の文字列か `HEAD`。
    pub branch: String,
    /// 追跡しているファイルのうち、commit していない変更があるもの。
    pub dirty: Vec<String>,
    /// 追跡していないファイル (`.gitignore` と `.git/info/exclude` で外したものは含まない)。
    pub untracked: Vec<String>,
    /// [`BASE`] が `HEAD` の祖先か。祖先なら fast-forward で merge できる。
    pub base_is_ancestor: bool,
    /// `just check` の前に記録した `HEAD` の commit。無ければ比べない。
    pub recorded: Option<String>,
    /// 今の `HEAD` の commit。
    pub head: String,
}

/// 枝を [`BASE`] に merge してよいか。止める理由を、確かめる順に 1 つだけ返す。
pub fn can_finish(given: &Finish) -> Result<(), String> {
    match given {
        f if detached(&f.branch) => {
            Err("detached HEAD の上にいる。merge する枝に移る。".to_string())
        }
        f if BASES.contains(&f.branch.as_str()) => {
            Err(format!("{} の上にいる。merge する枝に移る。", f.branch))
        }
        f if !f.dirty.is_empty() => Err(format!(
            "commit していない変更がある。commit してから `just finish` する: {}",
            f.dirty.join(", ")
        )),
        f if !f.untracked.is_empty() => Err(format!(
            "追跡していないファイルがある。commit するか消してから `just finish` する。\
             自分だけが使うファイルなら、`.git/info/exclude` に書く: {}",
            f.untracked.join(", ")
        )),
        f if !f.base_is_ancestor => Err(format!(
            "{BASE} が HEAD の祖先でないので、fast-forward で merge できない。\
             `git rebase {BASE}` してから `just finish` する。"
        )),
        Finish {
            recorded: Some(recorded),
            head,
            ..
        } if recorded != head => Err(format!(
            "`just check` の途中で HEAD が {recorded} から {head} に変わった。もう一度 `just finish` する。"
        )),
        _ => Ok(()),
    }
}

/// commit の件名に使う Conventional Commits の型 (docs/development.md の「作業の流れ」)。
const TYPES: &[&str] = &["feat", "fix", "docs", "chore", "refactor", "test"];

/// `git log --format=%x00%B` の出力から、`型: ` の形で始まらない件名と、日本語の文字を含まない
/// 件名を返す。件名は、メッセージの 1 行目である。空の件名は `(件名が無い)` として返す。
///
/// `%s` は 1 段落目の行をつないで 1 行にするので、2 行目の日本語も件名に含めてしまう。
/// 出力は、commit ごとに NUL で始まる。最初の NUL の前は commit ではない。
pub fn bad_subjects(log: &str) -> Vec<String> {
    log.split('\0')
        .skip(1)
        .map(|message| message.lines().next().unwrap_or(""))
        .filter(|subject| {
            let typed = TYPES.iter().any(|t| subject.starts_with(&format!("{t}: ")));
            !(typed && subject.chars().any(japanese))
        })
        .map(|subject| match subject.is_empty() {
            true => "(件名が無い)".to_string(),
            false => subject.to_string(),
        })
        .collect()
}

/// ひらがな、カタカナ、漢字か。
fn japanese(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

/// hook が動かす dev-checks のコードと、それが依存する crate。
const HOOK_SOURCES: &[&str] = &["crates/dev-checks/", "crates/spec/"];

/// merge で changed のファイルが変わったときに、ユーザーに頼む文。hook はインストールした
/// dev-checks で動くので、hook のコードが変わったらインストールし直してもらう。
/// AI はインストールしない (スキル leani-dev の「hook からの知らせ」)。
pub fn reinstall(changed: &[String]) -> Option<String> {
    let touched = changed.iter().any(|path| {
        HOOK_SOURCES.iter().any(|dir| path.starts_with(dir))
            || matches!(path.as_str(), "Cargo.toml" | "Cargo.lock")
    });
    match touched {
        true => Some(
            "hook のコードが変わった。ユーザーに `cargo install --path crates/dev-checks` を\
             実行してもらう。"
                .to_string(),
        ),
        false => None,
    }
}

/// hook が受け取った出来事。
#[derive(Debug, PartialEq)]
pub enum Event {
    /// Edit か Write でファイルを変えた。path はリポジトリの直下からの名前で、
    /// リポジトリの外のファイルは絶対パスのまま。
    PostEdit { path: String },
    /// AI が終わろうとしている。active は、Stop の hook が止めたあとにもう一度動いたとき true。
    Stop { active: bool },
}

/// hook の入力。
#[derive(Debug, PartialEq)]
pub struct Input {
    pub session: String,
    pub event: Event,
}

/// Claude Code が hook に渡す JSON を読む。root はリポジトリの直下。
pub fn input(raw: &str, root: &Path) -> Result<Input, String> {
    let value: Value = serde_json::from_str(raw).map_err(|e| format!("hook の入力: {e}"))?;
    let event = match value["hook_event_name"].as_str() {
        Some("PostToolUse") => Ok(Event::PostEdit {
            path: relative(
                value["tool_input"]["file_path"].as_str().unwrap_or(""),
                root,
            ),
        }),
        Some("Stop" | "SubagentStop") => Ok(Event::Stop {
            active: value["stop_hook_active"].as_bool().unwrap_or(false),
        }),
        other => Err(format!("扱わない hook: {other:?}")),
    }?;
    Ok(Input {
        session: value["session_id"].as_str().unwrap_or("").to_string(),
        event,
    })
}

fn relative(path: &str, root: &Path) -> String {
    match Path::new(path).strip_prefix(root) {
        Ok(rest) => rest.to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    }
}

const POST_HEAD: &str = "leani の開発の手順から外れているかもしれない (crates/dev-checks)。\
     直すか、理由があればそのまま続ける。";

const STOP_HEAD: &str = "終わる前の確認。leani の開発の手順から外れているかもしれない (crates/dev-checks)。\
     直すか、直さない理由をユーザーへの返事に書く。この知らせは、このセッションでは繰り返さない。";

/// hook の応答の JSON と、新しく返した知らせの名前。seen は、このセッションで既に返した知らせの名前。
/// 返す知らせが無ければ `(None, [])` を返す。
pub fn reply(event: &Event, found: &[Notice], seen: &[String]) -> (Option<String>, Vec<String>) {
    let (prefix, picked): (&str, Vec<&Notice>) = match event {
        Event::PostEdit { path } => ("post", found.iter().filter(|n| n.about(path)).collect()),
        Event::Stop { active: false } => ("stop", found.iter().collect()),
        Event::Stop { active: true } => ("stop", vec![]),
    };
    let fresh: Vec<(&Notice, String)> = picked
        .into_iter()
        .map(|n| (n, format!("{prefix}:{}", n.key())))
        .filter(|(_, key)| !seen.contains(key))
        .collect();
    let keys: Vec<String> = fresh.iter().map(|(_, key)| key.clone()).collect();
    let body = |head: &str| {
        std::iter::once(head.to_string())
            .chain(fresh.iter().map(|(n, _)| format!("- {}", n.text())))
            .collect::<Vec<_>>()
            .join("\n")
    };
    match (fresh.is_empty(), event) {
        (true, _) => (None, vec![]),
        (false, Event::PostEdit { .. }) => (
            Some(
                json!({"hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "additionalContext": body(POST_HEAD),
                }})
                .to_string(),
            ),
            keys,
        ),
        (false, Event::Stop { .. }) => (
            Some(json!({"decision": "block", "reason": body(STOP_HEAD)}).to_string()),
            keys,
        ),
    }
}

/// `git diff -U0` の出力から、足した `ja:` の行を `ファイル:行: 文` の形で返す。
pub fn added_texts(diff: &str) -> Vec<String> {
    diff.lines()
        .fold(
            (String::new(), 0usize, Vec::new()),
            |(file, line, out), text| match (text.strip_prefix("+++ "), text.strip_prefix('+')) {
                (Some(name), _) => (
                    name.strip_prefix("b/").unwrap_or(name).to_string(),
                    line,
                    out,
                ),
                (None, Some(added)) => {
                    let sentence = sentence(added);
                    let out = match sentence {
                        Some(s) => out
                            .into_iter()
                            .chain([format!("{file}:{line}: {s}")])
                            .collect(),
                        None => out,
                    };
                    (file, line + 1, out)
                }
                (None, None) => (file, hunk_start(text).unwrap_or(line), out),
            },
        )
        .2
}

/// 足した行が `ja:` の行なら、その文を `ja: ...` の形で返す。
fn sentence(added: &str) -> Option<String> {
    let trimmed = added.trim_start();
    let rest = trimmed
        .strip_prefix("///")
        .or_else(|| trimmed.strip_prefix("//!"))
        .unwrap_or(trimmed)
        .trim_start();
    match rest.starts_with("ja:") {
        true => Some(rest.trim_end().to_string()),
        false => None,
    }
}

/// `@@ -a,b +c,d @@` の c。
fn hunk_start(text: &str) -> Option<usize> {
    let after = text.strip_prefix("@@ ")?.split(" +").nth(1)?;
    after.split([',', ' ']).next().and_then(|n| n.parse().ok())
}

/// hook は sandbox の外で動くので、リポジトリの `.git/config` に書いたコマンドを git に実行させない。
/// 主に防ぐのは [`guard`] である。ここで fsmonitor を止め、`git diff` に `--no-ext-diff` と
/// `--no-textconv` を付けるのは、[`guard`] の既知のキーに漏れがあったときのためである。
/// `git diff` には `--ignore-submodules=all` も付ける。[`guard`] は submodule の config を
/// 確かめないので、git を submodule の中で動かさないためである。
///
/// `core.quotePath=false` を付けると、git は日本語のファイル名を `"\346..."` の形にせず、
/// そのまま出す。
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotePath=false"])
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        )),
    }
}

/// コマンドを動かさないことが分かっている、リポジトリの config のキー。
fn known(key: &str) -> bool {
    matches!(
        key,
        "core.repositoryformatversion"
            | "core.filemode"
            | "core.bare"
            | "core.logallrefupdates"
            | "core.ignorecase"
            | "core.precomposeunicode"
    ) || key.starts_with("user.")
        || (key.starts_with("remote.") && (key.ends_with(".url") || key.ends_with(".fetch")))
        || (key.starts_with("branch.") && (key.ends_with(".remote") || key.ends_with(".merge")))
}

/// `git config --list --show-scope --name-only -z` の出力から、リポジトリの config (local と
/// worktree) にある、コマンドを動かさないことが分かっていないキーを返す。
///
/// 出力は、scope とキーを NUL で区切って交互に並べたものである。subsection の名前には `=` や
/// 改行を書けるので、値と一緒に出す形 (`scope\tkey=value` の行) から `=` で切り出すと、
/// `remote.a.url=b.uploadpack` を `remote.a.url` と読み違える。
///
/// hook は sandbox の外で動く。`.git/config` に filter や fsmonitor のコマンドを書かれると、
/// `git diff` がそのコマンドを実行する。止めるキーを並べると漏れが残るので、動かしてよいキーを並べ、
/// それ以外のキーがあれば git を動かさない (docs/decisions.md)。ユーザーの global と system の
/// config は、ユーザーが自分で書いたものなので確かめない。
pub fn unknown_keys(list: &str) -> Vec<String> {
    list.split('\0')
        .collect::<Vec<_>>()
        .chunks_exact(2)
        .filter(|pair| matches!(pair[0], "local" | "worktree"))
        .map(|pair| pair[1])
        .filter(|key| !known(key))
        .map(str::to_string)
        .collect()
}

/// リポジトリの config に [`unknown_keys`] があれば、エラーを返す。git を動かす前に呼ぶ。
fn guard(root: &Path) -> Result<(), String> {
    let list = git(
        root,
        &["config", "--list", "--show-scope", "--name-only", "-z"],
    )?;
    match unknown_keys(&list).as_slice() {
        [] => Ok(()),
        keys => Err(format!(
            "リポジトリの git の config に、コマンドを動かさないことが分かっていないキーがあるので、git を動かさない: {}",
            keys.join(", ")
        )),
    }
}

/// [`BASE`] と今の commit が分かれた commit。[`BASE`] が無ければ `HEAD`。[`guard`] のあとに呼ぶ。
fn base(root: &Path) -> String {
    git(root, &["merge-base", "HEAD", BASE])
        .map(|id| id.trim().to_string())
        .unwrap_or_else(|_| "HEAD".to_string())
}

/// 作業ツリーの状態を git から読む。
pub fn tree(root: &Path) -> Result<Tree, String> {
    guard(root)?;
    let branch = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let diff = git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--name-only",
            &base(root),
        ],
    )?;
    let others = git(root, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(Tree {
        branch: branch.trim().to_string(),
        changed: diff
            .lines()
            .chain(others.lines())
            .map(str::to_string)
            .collect(),
    })
}

/// `docs/spec.md` を確かめるか。`docs/spec.md` はテストとストーリーから `crates/spec` が作るので、
/// それらか、`docs/spec.md` そのものを変えたときだけ確かめる。
pub fn checks_spec(tree: &Tree) -> bool {
    tree.changed.iter().any(|path| {
        is_test(path)
            || path.starts_with("crates/spec/")
            || matches!(path.as_str(), "docs/stories.toml" | "docs/spec.md")
    })
}

/// [`notices`] に、`docs/spec.md` がテストと合っていないことの知らせを足す ([`checks_spec`])。
pub fn all(root: &Path, tree: &Tree) -> Vec<Notice> {
    let spec = match checks_spec(tree) {
        true => spec::check(root)
            .err()
            .map(Notice::SpecStale)
            .into_iter()
            .collect(),
        false => vec![],
    };
    notices(tree).into_iter().chain(spec).collect()
}

/// [`BASE`] から足したテストの文。[`BASE`] から作業ツリーまでの差分と、追跡していない
/// テストのファイルの全体から集める。追跡していないファイルは `git diff` に出ないためである。
/// 追跡していないファイルのうち、`.rs` と `.py` でないもの (画像や `.DS_Store`) は読まない。
pub fn test_texts(root: &Path) -> Result<Vec<String>, String> {
    guard(root)?;
    let tracked = git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "-U0",
            &base(root),
            "--",
            "crates/leani/tests",
            "tests",
        ],
    )
    .map(|diff| added_texts(&diff))?;
    let untracked = git(
        root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--",
            "crates/leani/tests",
            "tests",
        ],
    )?
    .split('\0')
    .filter(|file| file.ends_with(".rs") || file.ends_with(".py"))
    .map(|file| {
        std::fs::read_to_string(root.join(file))
            .map(|content| file_texts(file, &content))
            .map_err(|e| format!("{file}: {e}"))
    })
    .collect::<Result<Vec<_>, _>>()?;
    Ok(tracked
        .into_iter()
        .chain(untracked.into_iter().flatten())
        .collect())
}

/// ファイルの全体から、`ja:` の行を `ファイル:行: 文` の形で返す。
fn file_texts(file: &str, content: &str) -> Vec<String> {
    content
        .lines()
        .enumerate()
        .filter_map(|(i, line)| sentence(line).map(|s| format!("{file}:{}: {s}", i + 1)))
        .collect()
}

/// 今の枝の名前。detached HEAD なら空の文字列。[`guard`] のあとに呼ぶ。
fn branch(root: &Path) -> Result<String, String> {
    git(root, &["branch", "--show-current"]).map(|name| name.trim().to_string())
}

/// `just start` の前の確認。name を枝の名前に使えるかと、[`can_start`] を確かめる。
pub fn start(root: &Path, name: &str) -> Result<(), String> {
    guard(root)?;
    git(root, &["check-ref-format", "--branch", name])
        .map_err(|_| format!("枝の名前に使えない: {name}"))?;
    can_start(&branch(root)?)
}

/// `just finish` の merge の前の確認。[`can_finish`] と、[`BASE`] から足した commit の
/// 件名 ([`bad_subjects`]) を確かめる。recorded は `just check` の前に記録した `HEAD`。
pub fn finish(root: &Path, recorded: Option<&str>) -> Result<(), String> {
    guard(root)?;
    let lines = |out: String| out.lines().map(str::to_string).collect::<Vec<_>>();
    let given = Finish {
        branch: branch(root)?,
        dirty: git(
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=all",
                "--name-only",
                "HEAD",
            ],
        )
        .map(lines)?,
        untracked: git(root, &["ls-files", "--others", "--exclude-standard"]).map(lines)?,
        // 祖先でなければ git は 1 で終わるので、エラーを「祖先でない」と読む。
        base_is_ancestor: git(root, &["merge-base", "--is-ancestor", BASE, "HEAD"]).is_ok(),
        recorded: recorded.map(str::to_string),
        head: git(root, &["rev-parse", "HEAD"])?.trim().to_string(),
    };
    can_finish(&given)?;
    let range = format!("{BASE}..HEAD");
    let log = git(
        root,
        &["log", "--no-show-signature", "--format=%x00%B", &range],
    )?;
    match bad_subjects(&log).as_slice() {
        [] => Ok(()),
        bad => Err(format!(
            "commit の件名を `feat: ` のような型で始め、日本語で書く。\
             `git commit --amend` か `git rebase` で直してから `just finish` する:\n{}",
            bad.join("\n")
        )),
    }
}

/// `just finish` の merge のあとの案内。old は merge の前の [`BASE`]、new は merge した commit。
pub fn after_finish(root: &Path, old: &str, new: &str) -> Result<Option<String>, String> {
    guard(root)?;
    git(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--name-only",
            old,
            new,
        ],
    )
    .map(|out| reinstall(&out.lines().map(str::to_string).collect::<Vec<_>>()))
}

/// [`test_texts`] の 1 行 (`ファイル:行: 文`) を、場所と文に分ける。
fn place_and_text(line: &str) -> (&str, &str) {
    line.split_once(": ").unwrap_or((line, ""))
}

/// AI の答え (`test-texts.json` の要素) のキー。
const ANSWER_KEYS: &[&str] = &["place", "text", "verdict", "reason", "fixed"];

/// AI の答えの 1 つの要素。ng は、ng のときの理由と直した文。
struct Answer {
    place: String,
    text: String,
    ng: Option<(String, String)>,
}

/// ng の直した文 (fixed) が、元の文 (text) の直しとして使えないときに、その理由を返す。
/// fixed は `ja:` で始まり、その後ろに文があり、text と違わなければならない。
fn fixed_problem(text: &str, fixed: &str) -> Option<String> {
    match fixed.strip_prefix("ja:") {
        None => Some(format!("fixed が ja: で始まらない: {fixed}")),
        Some(rest) if rest.trim().is_empty() => Some("fixed の ja: の後ろに文が無い".to_string()),
        Some(_) if fixed.trim() == text.trim() => Some("fixed が元の文と同じ".to_string()),
        Some(_) => None,
    }
}

/// 答えの 1 つの要素を確かめて返す。
fn answer_item(item: &Value) -> Result<Answer, String> {
    let field = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_string);
    let object = item
        .as_object()
        .ok_or_else(|| format!("要素がオブジェクトでない: {item}"))?;
    let unknown: Vec<&String> = object
        .keys()
        .filter(|k| !ANSWER_KEYS.contains(&k.as_str()))
        .collect();
    let (place, text) = match (field("place"), field("text"), unknown.is_empty()) {
        (Some(place), Some(text), true) => (place, text),
        _ => {
            return Err(format!(
                "place と text が文字列でないか、知らないキーがある: {item}"
            ));
        }
    };
    let given = |key: &str| field(key).filter(|v| !v.trim().is_empty());
    match (
        field("verdict").as_deref(),
        given("reason"),
        given("fixed"),
        object.contains_key("reason") || object.contains_key("fixed"),
    ) {
        (Some("ok"), _, _, false) => Ok(Answer {
            place,
            text,
            ng: None,
        }),
        (Some("ng"), Some(reason), Some(fixed), _) => match fixed_problem(&text, &fixed) {
            Some(problem) => Err(format!("{place}: {problem}")),
            None => Ok(Answer {
                place,
                text,
                ng: Some((reason, fixed)),
            }),
        },
        (Some("ok"), _, _, true) => Err(format!("{place}: ok に reason か fixed がある")),
        (Some("ng"), _, _, _) => Err(format!("{place}: ng に reason か fixed が無い")),
        _ => Err(format!("{place}: verdict が ok でも ng でもない")),
    }
}

/// AI の答え (`test-texts.json` の中身) を、今の [`test_texts`] の行 (current) と比べて確かめ、ng の文を
/// 1 つずつ人が読む形で返す。答えの場所と文の組は、今の行の組と 1 つずつ対応しなければならない。
/// 文を直したあとの古い答えと、あとから足した文に答えが無いことは、ここでエラーになる。
pub fn check_test_texts(current: &[String], answer: &str) -> Result<Vec<String>, String> {
    let items: Vec<Value> = match serde_json::from_str::<Value>(answer) {
        Ok(Value::Array(items)) => items,
        Ok(_) => return Err("test-texts.json が配列でない".to_string()),
        Err(e) => return Err(format!("test-texts.json: {e}")),
    };
    let (answers, shape): (Vec<_>, Vec<_>) = items.iter().map(answer_item).partition(Result::is_ok);
    let answers: Vec<_> = answers.into_iter().filter_map(Result::ok).collect();
    let shape = shape.into_iter().filter_map(Result::err);
    let wanted: Vec<(&str, &str)> = current.iter().map(|l| place_and_text(l)).collect();
    let count = |place: &str, text: &str| {
        answers
            .iter()
            .filter(|a| a.place == place && a.text == text)
            .count()
    };
    let missing = wanted
        .iter()
        .filter(|(p, t)| count(p, t) == 0)
        .map(|(p, t)| format!("{p}: 答えに無い: {t}"));
    let twice = wanted
        .iter()
        .filter(|(p, t)| count(p, t) > 1)
        .map(|(p, t)| format!("{p}: 答えに 2 回以上ある: {t}"));
    let extra = answers
        .iter()
        .filter(|a| !wanted.contains(&(a.place.as_str(), a.text.as_str())))
        .map(
            |Answer {
                 place: p, text: t, ..
             }| format!("{p}: 今の文に無い (古い答えか、場所か文の写し間違い): {t}"),
        );
    let errors: Vec<String> = shape.chain(missing).chain(twice).chain(extra).collect();
    match errors.is_empty() {
        true => Ok(answers
            .iter()
            .filter_map(|Answer { place, text, ng }| {
                ng.as_ref().map(|(reason, fixed)| {
                    format!(
                        "{place}: {text}\n  理由: {reason}\n  直した文: {fixed}\n  \
                         関数名か mod の名前も変える (docs/development.md の「作業の流れ」)"
                    )
                })
            })
            .collect()),
        false => Err(errors.join("\n")),
    }
}

/// リポジトリに置いた yomiyasu の lint のディレクトリ。`just yomiyasu-update` で入れ替える。
pub const LINT_DIR: &str = "vendor/yomiyasu";

/// [`LINT_DIR`] の `SOURCE` の中身 (raw) から `ref` と `commit` の値を読み、
/// 版を `ref (commit の先頭の 7 文字)` の形で返す。
pub fn lint_version(raw: &str) -> Option<String> {
    let value = |key: &str| {
        raw.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
    };
    match (value("ref"), value("commit")) {
        (Some(name), Some(commit)) => {
            Some(format!("{name} ({})", commit.get(..7).unwrap_or(commit)))
        }
        _ => None,
    }
}

/// yomiyasu の lint の指摘のうち、leani-dev で使うもの。
#[derive(Debug, PartialEq)]
pub struct Finding {
    pub line: u64,
    pub rule: String,
    pub message: String,
}

/// docs/development.md の決まりと食い違うので、外す規則。
const IGNORED_RULES: &[&str] = &[
    // 箇条書きと表のほうが読みやすい所は、そのまま残す (ユーザーの指示)。
    "excess_list",
];

/// yomiyasu の lint の `--json` の出力 (raw) から、[`IGNORED_RULES`] を除いた指摘を返す。
/// 版によって形が変わるので、`findings` の `rule`、`line`、`message` だけを読む。
pub fn kept_findings(raw: &str) -> Result<Vec<Finding>, String> {
    let value: Value = serde_json::from_str(raw).map_err(|e| format!("lint の出力: {e}"))?;
    let findings = value
        .get("findings")
        .and_then(Value::as_array)
        .ok_or("lint の出力に findings が無い")?;
    findings
        .iter()
        .map(|f| {
            let text = |key: &str| f.get(key).and_then(Value::as_str).map(str::to_string);
            match (
                text("rule"),
                f.get("line").and_then(Value::as_u64),
                text("message"),
            ) {
                (Some(rule), Some(line), Some(message)) => Ok(Finding {
                    line,
                    rule,
                    message,
                }),
                _ => Err(format!("lint の指摘の形が違う: {f}")),
            }
        })
        .filter(|f| match f {
            Ok(f) => !IGNORED_RULES.contains(&f.rule.as_str()),
            Err(_) => true,
        })
        .collect()
}

/// 使う yomiyasu の lint のスクリプトと版。[`LINT_DIR`] に置いたものを使う。
pub fn find_lint(root: &Path) -> Result<(PathBuf, String), String> {
    let dir = root.join(LINT_DIR);
    let source = dir.join("SOURCE");
    std::fs::read_to_string(&source)
        .ok()
        .and_then(|raw| lint_version(&raw))
        .map(|version| (dir.join("yomiyasu_lint.py"), version))
        .ok_or(format!(
            "{}: ref と commit を読めない。just yomiyasu-update <タグ> で取り込み直す",
            source.display()
        ))
}

/// yomiyasu の lint (script) を 1 つのファイルに動かし、[`kept_findings`] を返す。
pub fn lint_file(root: &Path, script: &Path, file: &Path) -> Result<Vec<Finding>, String> {
    let out = Command::new("python3")
        .arg(script)
        .arg(file)
        .arg("--json")
        .current_dir(root)
        .output()
        .map_err(|e| format!("python3: {e}"))?;
    // 指摘があるときに 1 で終わる版があるので、0 と 1 は出力を読む。
    match out.status.code() {
        Some(0 | 1) => kept_findings(&String::from_utf8_lossy(&out.stdout)),
        _ => Err(format!(
            "{}: {}",
            file.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}
