//! 入力を 1 行ずつ受け取り、エンジンに送って結果を表示する (副作用)。
//!
//! 式と宣言の評価、`:{ ... :}`、エンジンの再起動、init、`:l` `:r` `:reset` `:undo`
//! `:save`、履歴、`:help` `:time` `:restart` `:quit` `:!`、証明モード、`:env`、`:t` `:i`
//! `:p` `:loogle` `:abbrev`、Tab 補完がある。`:` で始まるコマンドは子モジュールの
//! `commands` に、証明モードと `sorry` の保留は `proof` に分けてある。
//!
//! 入力を読むループは `Repl` の外 (`cli::run`) に置く。`Repl` は `feed_line` で 1 行
//! ずつ受け取るだけなので、端末、パイプ、テストのどれからでも同じように呼べる。
//!
//! Tab 補完は `complete` で受け取る。何を補完するかの判定は `leani_core::pure` に、
//! ファイルと PATH を読む候補は `leani_read::complete` にあり、ここではエンジンに
//! 問い合わせる定数名の候補と、そのキャッシュだけを持つ。

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Instant;

use leani_core::pure::{
    Style, block_continues, cache_usable, classify, classify_tac, complete_hits, continues,
    ends_proof, errors, explicit_entry, full_names, has_error, head_line, indent_code, last_json,
    lean_str, lean_strs, meta_names, name_chunk, nested_action, not_evaluable_reason,
    only_comments, only_queries, own_names, scope_of, sorries, starts_with_do, strip_imports,
    tactic_undo, text,
};
use leani_core::queries::{COMPLETE_QUERY, META_LINE, PARSE_PROBE, SCOPE_QUERY, fill};
use leani_core::types::{Candidate, EngineFault, Json, Kind, Output, Proof, Scope, State};
use leani_read::complete::candidates;
use leani_read::config::{EnvConfig, config_envs};
use leani_read::places::{COMPLETE_CAP, Ctx};

use crate::engine::{Engine, ExchangeHook, Replay, Undone, strerror};
use crate::history::BlockHistory;
use crate::search::Search;
use crate::show::{panic_check, render};

mod commands;
mod proof;

pub const HELP: &str = "\
式を書くと #eval で評価する。宣言はそのまま実行する。入力が終わったかは Lean のパーサで
判定する。インデントした行か | で始まる行が続くあいだは入力を読み続け、空行で入力を
確定する。確定した直後にインデントした行を書くと、直前の入力の続きとして読み直す。
\\to のような略記は space か Tab で記号に変換する。Tab は記号のあとに空白を入れない。

  :t, :type <expr>    型を表示する (#check)
  :i, :info <name>    型と docstring を表示する
  :p, :print <name>   定義を表示する (#print)
  :loogle <q>         定理を検索する (外部サービスに問い合わせる)
                      例: :loogle |- ?a + ?b = ?b + ?a
                      名前、型、結論 (|- を付ける)、名前に含まれる語 (\"commutative\")
  :l, :load <file>    ファイルを読み込む (実行した宣言は捨てる)
  :r, :reload         ファイルを読み込み直す (読み込んでいなければ :reset)
  :reset              宣言をすべて取り消す (:l したあとは読み込んだ直後に戻る)
  :undo [n]           直前の n 件の宣言を取り消す
  :env [name]         今の環境を表示する / 設定した環境に切り替えて再起動する
  :prove [n]          n 番目の sorry の証明モードを始める
  :goals, :g          残っている sorry とゴールを表示する
  :save <file>        実行した宣言を .lean に書き出す (:l で読み込める)
  :time [on|off]      実行時間の表示を切り替える / on か off にする
  :{ ... :}           複数行を明示的に囲む
  :! <cmd>            shell のコマンドを実行する
  :abbrev [s]         略記の一覧を表示する
                      s が記号ならその記号の略記、それ以外なら s で始まる略記
  :restart            エンジンを再起動して、宣言を再実行する
  :help, :h, :?       このヘルプを表示する
  :q, :quit           終了する (Ctrl-D)

証明モード (⊢>) では 1 回の入力が 1 タクティクになる。:goals :script :undo :done を
使える。証明モードの :help は、証明モードのコマンドだけを表示する。
";

pub const PROOF_HELP: &str = "証明モード: 1 回の入力が 1 タクティク。:goals ゴール  :script スクリプト  :undo 取り消す  :done 終了";

/// Tab 補完に出す `:` コマンドの名前。ヘルプから取り出す。
pub static META_NAMES: LazyLock<Vec<String>> = LazyLock::new(|| meta_names(HELP));

/// 再実行できなかった宣言は `Engine` の unplayed に保留する。保留にしたことを知らせる文。
pub const PENDING_HINT: &str = "これらの宣言は環境に追加せず、保留にした。:restart で再実行できる";

/// `:prove` を待っている sorry と、その sorry を含む宣言。
///
/// 保留するのは直前の宣言の sorry だけである。環境を変える操作は、保留を捨てるか、
/// 今の環境の宣言の sorry で作り直す。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub sorries: Vec<Json>,
    /// sorry を含む宣言のソース。
    pub src: String,
    /// その宣言が作った env id。`:undo` などで環境が変わっていたら、sorry を置き換える
    /// ときに宣言を取り消さない (二重に pop して手前の宣言が消えるため)。
    pub env: Option<i64>,
    /// `:prove` で選んだ sorry (位置つき)。
    pub at: Option<Json>,
}

/// 直前に送った入力。インデント行を受け取ったときに直前の入力に戻れるよう保存しておく。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub src: String,
    /// 環境を進めたか (取り消すべきか)。
    pub advanced: bool,
    /// 証明モードでのタクティクだったか。
    pub proof: bool,
    pub env_before: Option<i64>,
}

/// rewind で取り消したもの。書き直さずにやめたら `restore_undone` が戻す。
#[derive(Clone, Debug)]
enum Rewound {
    /// 取り消した宣言と、その宣言の sorry の保留。
    Decl(Undone, Option<Held>),
    /// タクティクを取り消す前の証明モードの状態。
    Tactic(Proof),
}

/// `feed_*` が 1 行をどう扱ったか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// buf に追加したので、完結したかをパーサに問い合わせる。
    Probe,
    /// この行の処理は終わった。
    Done,
    /// `:quit`。ループを抜ける。
    Quit,
}

/// `Engine::new` がエンジンを用意する進み具合を `Output` に流す。
struct ToOutput<'a>(&'a mut dyn Output);

impl io::Write for ToOutput<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.put(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// どのプロセスのどの環境か (世代, env)。補完のキャッシュと open の一覧が、
/// 問い合わせたときの環境を覚えるのに使う。
type EnvAt = (u64, Option<i64>);

/// 1 つのセッション。
///
/// セッションの状態 (入力バッファ、直前の入力、証明モード、保留した sorry) を持つのは
/// `Engine` とこの struct だけ。`Engine` の状態は `Engine` のメソッドだけが書き換え、
/// `Repl` は `Engine` のフィールドに直接触らない。
pub struct Repl {
    ctx: Ctx,
    out: Box<dyn Output>,
    style: Style,
    eng: Engine,
    /// `:loogle` の問い合わせ先。テストでは偽物に差し替える。
    search: Box<dyn Search>,

    // 補完のキャッシュ
    /// `name_chunk` ごとの定数名と、取得したときの (世代, env) (`chunks` を参照)。
    comp_cache: HashMap<String, (EnvAt, Vec<String>)>,
    /// 今の namespace と open。(世代, env) が変わったら問い合わせ直す。
    scope: Option<(EnvAt, Scope)>,
    /// REPL で実行した宣言の名前と、集めたときのログ。ログが変わったら集め直す。
    /// ログの長さだけを比べると、`:undo` のあとに同じ数の宣言を足したときに、ログが
    /// 変わったことを検出できない。
    own: (Option<Vec<String>>, Vec<String>),

    // 入力バッファ
    buf: Vec<String>,
    /// 構文的に完結しているときの送り方。
    ready: Option<Kind>,
    last: Option<Last>,
    /// `:{ ... :}` の中か。
    explicit: bool,
    /// rewind で取り消したもの。
    undone: Option<Rewound>,
    show_time: bool,
    /// このセッションで `:save` したパス。同じパスへの 2 回目以降は上書きする。
    saved: HashSet<String>,
    /// 標準入力と標準出力が端末のときだけ履歴を残す。パイプからの入力は履歴にしない。
    history: Option<BlockHistory>,

    // 証明モード
    proof: Option<Proof>,
    held: Option<Held>,

    /// `:env` で元の環境にも戻れなくなった理由。環境が無いまま続けても、どの入力も
    /// エラーになるだけなので、`feed` はループを抜けるよう true を返す。端末はこの
    /// 理由を表示して終了する。
    lost: Option<String>,
    /// `:env` の切り替えで boot に失敗して終了させたエンジン。プロセスを残して
    /// いないことをテストが確かめる。
    #[cfg(feature = "testing")]
    failed: Vec<Engine>,
}

impl Repl {
    /// エンジンを起動して起点の環境を作る。表示はすべて `out` に出す。
    /// `preload` は起動時に `:l` するファイル (`leani file.lean`)。`search` は
    /// `:loogle` の問い合わせ先。
    pub fn new(
        ctx: &Ctx,
        cfg: EnvConfig,
        preload: Option<&str>,
        mut out: Box<dyn Output>,
        search: Box<dyn Search>,
    ) -> Result<Repl, EngineFault> {
        let style = Style { color: ctx.color };
        let eng = boot_engine(ctx, cfg, &mut None, out.as_mut(), style).map_err(|(e, _)| e)?;

        let mut repl = Repl {
            ctx: ctx.clone(),
            out,
            style,
            eng,
            search,
            comp_cache: HashMap::new(),
            scope: None,
            own: (None, Vec::new()),
            buf: Vec::new(),
            ready: None,
            last: None,
            explicit: false,
            undone: None,
            show_time: false,
            saved: HashSet::new(),
            history: history_for(ctx),
            proof: None,
            held: None,
            lost: None,
            #[cfg(feature = "testing")]
            failed: Vec::new(),
        };
        repl.begin(preload);
        Ok(repl)
    }

    /// 起動した直後にすることを行う。init を実行し、`preload` があれば `:l` する。
    fn begin(&mut self, preload: Option<&str>) {
        // ディレクトリのように読めないものがあれば、`apply_init` が読めないと表示する。
        // LEANI_INIT で指定したファイルが無いときは、パスの書き間違いに気づけるように
        // 知らせる。
        if Path::new(&self.ctx.init).exists() {
            self.apply_init();
        } else if self.ctx.init_given {
            let init = &self.ctx.init;
            self.out
                .fail(&self.style.red(&format!("init ファイルが無い: {init}")));
        }
        if let Some(path) = preload {
            self.load(path, true);
        }
    }

    /// 新しいエンジンに入れ替えて、セッションの状態を起動した直後に戻す。
    fn install(&mut self, eng: Engine, preload: Option<&str>) {
        self.eng = eng;
        self.forget();
        self.begin(preload);
    }

    /// セッションの状態を起動した直後に戻す。補完のキャッシュも捨てる (別の
    /// エンジンの環境のものなので)。
    fn forget(&mut self) {
        self.buf.clear();
        self.ready = None;
        self.last = None;
        self.explicit = false;
        self.undone = None;
        self.show_time = false;
        self.proof = None;
        self.held = None;
        self.comp_cache.clear();
        self.scope = None;
        self.own = (None, Vec::new());
    }

    // -- 読むためのメソッド -------------------------------------------------

    pub fn eng(&self) -> &Engine {
        &self.eng
    }

    /// テストが `Engine` の差し込み口や `alive` を使うため。
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn eng_mut(&mut self) -> &mut Engine {
        &mut self.eng
    }

    pub fn held(&self) -> Option<&Held> {
        self.held.as_ref()
    }

    pub fn proof(&self) -> Option<&Proof> {
        self.proof.as_ref()
    }

    pub fn ready(&self) -> Option<Kind> {
        self.ready
    }

    pub fn buf(&self) -> &[String] {
        &self.buf
    }

    pub fn last(&self) -> Option<&Last> {
        self.last.as_ref()
    }

    pub fn explicit(&self) -> bool {
        self.explicit
    }

    /// 入力の履歴。端末 (`term`) が Ctrl-P で呼び出すのに使う。端末でなければ None。
    pub fn history(&self) -> Option<&BlockHistory> {
        self.history.as_ref()
    }

    pub fn show_time(&self) -> bool {
        self.show_time
    }

    /// `:env` で元の環境にも戻れなくなった理由。`feed` が true を返したあとに
    /// 呼び出し元が確かめ、あれば表示して終了する。
    pub fn env_lost(&self) -> Option<&str> {
        self.lost.as_deref()
    }

    /// `:env` の切り替えで boot に失敗したエンジン。テストだけが使う。
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn failed_engines_mut(&mut self) -> &mut [Engine] {
        &mut self.failed
    }

    /// init ファイルのパスを差し替える。テストだけが使う。
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_init(&mut self, path: &str) {
        self.ctx.init = path.to_string();
    }

    /// rewind で取り消した宣言を直接置く。テストだけが使う。
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_undone(&mut self, undone: Undone) {
        self.undone = Some(Rewound::Decl(undone, None));
    }

    /// 次の入力のプロンプト。ブロックの途中なら ` | `、証明モードでは `⊢> `。
    pub fn prompt(&self) -> String {
        match self.proof {
            _ if self.pending() => self.style.dim(" | "),
            Some(_) => self.style.c("35", "⊢> "),
            None => self.style.c("36", &self.eng.cfg().prompt),
        }
    }

    /// 入力の途中か (ブロックの続きの行か、`:{ ... :}` の中)。
    pub fn pending(&self) -> bool {
        !self.buf.is_empty() || self.explicit
    }

    /// 表示の出力先。ループが改行や、行を読めなかったことを表示するのに使う。
    pub fn out(&mut self) -> &mut dyn Output {
        self.out.as_mut()
    }

    /// Ctrl-C のフラグを読んで消す。消さないと、そのあとの再起動まで中断される。
    pub fn take_interrupt(&self) -> bool {
        self.ctx.interrupted.swap(false, SeqCst)
    }

    /// Ctrl-C で入力中のブロックを捨てる。直前の入力の続きとしても読み直さない。
    pub fn cancel(&mut self) {
        self.discard();
        self.last = None;
        self.out.write("^C");
    }

    // -- 補完 -------------------------------------------------------------

    /// カーソルの前の文字列 `text` に対する Tab 補完の候補。
    ///
    /// 定数名はエンジンに問い合わせるので、`:` コマンドや略記の途中では問い合わせない
    /// (`leani_read::complete::candidates` が、必要なときだけ `complete_names` を呼ぶ)。
    pub fn complete(&mut self, text: &str) -> Vec<Candidate> {
        let ctx = self.ctx.clone();
        candidates(
            &ctx,
            text,
            &mut |prefix| self.complete_names(prefix),
            &|| config_envs(&ctx),
            &META_NAMES,
        )
    }

    /// 今の環境で短い名前で書ける定数のうち、prefix で始まるもの。
    ///
    /// `open Lean` のあとの `Json.pa` は `Lean.Json.pa` として探し、`Lean.` を
    /// 取り除いて返す。namespace の中なら、その名前空間と親の名前空間からも同じ
    /// ように探す。
    pub fn complete_names(&mut self, prefix: &str) -> Vec<String> {
        if prefix.chars().count() < 2 {
            return Vec::new();
        }
        let scope = self.scope_now();
        let keys: BTreeSet<String> = full_names(prefix, &scope.opens)
            .iter()
            .map(|(_, full)| name_chunk(full).to_string())
            .collect();
        let chunks = self.chunks(&keys);
        let own = self.own_names_now();
        complete_hits(prefix, &scope, &chunks, &own)
    }

    /// 名前空間ごとの定数名の一覧。キャッシュに無いものは、定数を 1 回走査して
    /// まとめて取得する。
    ///
    /// キャッシュは、取得したときの環境が今の環境の元になっている間だけ使う
    /// (`cache_usable`)。宣言を 1 つ実行するたびにキャッシュを捨てると Mathlib では
    /// 毎回 1.1 秒かかるので、REPL で実行した宣言の名前だけを leani 側で追加する。
    /// open する名前空間が増えても、定数の走査は 1 回で済ませる。問い合わせ直しに
    /// 失敗したときも、使えないキャッシュは返さない。
    fn chunks(&mut self, keys: &BTreeSet<String>) -> BTreeMap<String, Vec<String>> {
        let now = (self.eng.generation(), self.eng.env());
        let missing: Vec<String> = keys
            .iter()
            .filter(|k| self.cached(k).is_none())
            .cloned()
            .collect();
        if !missing.is_empty() {
            let query = fill(
                COMPLETE_QUERY,
                &[&lean_strs(&missing), &COMPLETE_CAP.to_string()],
            );
            let out = self.quiet(|eng| eng.query(&query)).flatten();
            let got = last_json(out.as_deref());
            if let Some(arrays) = got.as_ref().and_then(Json::as_array)
                && arrays.len() == missing.len()
            {
                for (k, names) in missing.iter().zip(arrays) {
                    let names: Vec<String> = list_of_strings(names);
                    self.comp_cache.insert(k.clone(), (now, names));
                }
            }
        }
        keys.iter()
            .filter_map(|k| self.cached(k).map(|names| (k.clone(), names.clone())))
            .collect()
    }

    /// `key` のキャッシュ。取得したときの環境が今の環境の元になっていなければ None。
    fn cached(&self, key: &str) -> Option<&Vec<String>> {
        let (at, names) = self.comp_cache.get(key)?;
        let eng = &self.eng;
        cache_usable(*at, eng.generation(), eng.env(), eng.stack()).then_some(names)
    }

    /// 今の namespace と open。環境が変わったときだけ問い合わせ直す。
    ///
    /// open は宣言と同じく環境ごとに repl が保存しているので、入力した文字列から
    /// 解析するより正確に取得できる (`open X in` は含まれず、`hiding` や
    /// `renaming` も反映される)。この問い合わせは定数を走査しないので、Mathlib
    /// でも数十ミリ秒で終わる。
    fn scope_now(&mut self) -> Scope {
        let key = (self.eng.generation(), self.eng.env());
        match &self.scope {
            Some((at, scope)) if *at == key => scope.clone(),
            _ => {
                let out = self.quiet(|eng| eng.query(SCOPE_QUERY)).flatten();
                let scope = scope_of(last_json(out.as_deref()).as_ref());
                self.scope = Some((key, scope.clone()));
                scope
            }
        }
    }

    /// 補完の問い合わせ。`guard` と違って、エンジンが異常終了していても再起動しない。
    ///
    /// 補完は行編集の途中 (端末が raw モードのとき) に呼ばれる。そこで再起動すると、
    /// 再起動の表示と replay の結果が入力の行に混ざり、証明モードや直前の入力の状態も
    /// 失われる。候補を返さずに、再起動は次の入力の `guard` に任せる。
    fn quiet<T>(&mut self, f: impl FnOnce(&mut Engine) -> Result<T, EngineFault>) -> Option<T> {
        f(&mut self.eng).ok()
    }

    /// REPL で実行した宣言の名前。ログが変わったときだけ集め直す。
    fn own_names_now(&mut self) -> Vec<String> {
        let log = self.eng.log();
        if self.own.0.as_deref() != Some(log) {
            self.own = (Some(log.to_vec()), own_names(log));
        }
        self.own.1.clone()
    }

    // -- 起動 -------------------------------------------------------------

    /// init ファイルを起動直後の環境で実行する。
    ///
    /// `:l` と違って環境を作り直さない。ここで実行した宣言は base に含めるので
    /// `:reset` しても消えない (GHCi の .ghci と同じ扱い)。
    pub fn apply_init(&mut self) {
        let init = self.ctx.init.clone();
        let text = match std::fs::read_to_string(&init) {
            Ok(text) => text,
            Err(e) => {
                let why = strerror(&e);
                self.out
                    .fail(&self.style.red(&format!("{init} が読めない ({why})")));
                return;
            }
        };

        let src = strip_imports(&text);
        if src.trim().is_empty() {
            return;
        }

        let Some(resp) = self.guard_quiet(|eng| eng.run_init(&src)) else {
            return;
        };
        if has_error(&resp) {
            self.out
                .fail(&self.style.red(&format!("{init} にエラーがある:")));
            render(self.out.as_mut(), self.style, &resp, &src, 0, 0);
        } else {
            self.out
                .write(&self.style.dim(&format!("-- {init} を読み込んだ")));
        }
    }

    /// 履歴に 1 件として追加する。複数行の宣言も全体で 1 件になる。
    fn remember(&mut self, src: &str) {
        if let Some(history) = &self.history
            && !src.trim().is_empty()
        {
            history.record(src.trim_end());
        }
    }

    // -- 再起動 -----------------------------------------------------------

    /// エンジンを再起動して宣言を replay する。再起動できなかったときと、replay を
    /// 途中で打ち切ったとき (Ctrl-C か異常終了) は None を返す。
    ///
    /// boot が失敗する (import に問題がある / Ctrl-C で中断した) ことはよくある。
    /// 宣言は `Engine` 側に残るので、ユーザーは原因を直してから `:restart` で再実行
    /// できる。ここでエラーを返すとセッションごと終了するので、エラーは返さない。
    fn revive(&mut self) -> Option<Replay> {
        let out = match self.eng.restart(&mut ToOutput(self.out.as_mut())) {
            Ok(out) => out,
            Err(EngineFault::Interrupted) => {
                self.out.write(
                    &self
                        .style
                        .yellow("^C 再起動を中断した。:restart でやり直せる"),
                );
                self.fold_proof();
                return None;
            }
            Err(e) => {
                let why = reason(&e);
                self.out.fail(
                    &self
                        .style
                        .red(&format!("エンジンを再起動できなかった: {why}")),
                );
                self.out
                    .write(&self.style.dim("  原因を直してから :restart"));
                self.fold_proof();
                return None;
            }
        };

        self.proof = None;
        self.last = None;
        self.clear_pending();
        self.out.write(&self.style.dim(&format!(
            "宣言 {} 件を再実行した (env {})",
            out.done.len(),
            env_text(self.eng.env())
        )));
        if out.interrupted {
            self.out.write(&self.style.yellow("^C 再実行を中断した"));
        }
        self.report_replay(&out);
        self.reattach(&out);
        if out.aborted() { None } else { Some(out) }
    }

    /// 再起動に失敗したときの後始末。環境が無いので、直前の入力に戻ることもできない。
    ///
    /// 再起動に失敗したときも証明モードを終了する。終了しないと、無効になった
    /// proofState を保持したままになり、leani はどの行にも赤い
    /// "Unknown proof state." だけを返す証明モードのままになる。
    fn fold_proof(&mut self) {
        self.last = None;
        if self.proof.is_some() {
            self.drop_proof();
        }
        self.proof = None;
        // 保留している proofState も終了したプロセスのもの。残すと :goals が
        // 環境に無い宣言のゴールを表示し、:prove がその無効な proofState で証明モードを
        // 始める。
        self.clear_pending();
    }

    /// replay で再実行できなかったものを報告する。表示しないと、ユーザーは再実行できなかった
    /// 宣言があることに気付けない。
    fn report_replay(&mut self, out: &Replay) {
        for note in &out.notes {
            self.out.write(&self.style.yellow(note));
        }
        for src in &out.failed {
            self.out.write(&self.style.yellow(&format!(
                "再実行に失敗した宣言: {}",
                head_line(src, HEAD_WIDTH)
            )));
        }
        if !out.skipped.is_empty() {
            self.out.write(
                &self
                    .style
                    .yellow(&format!("再実行しなかった宣言: {} 件", out.skipped.len())),
            );
        }
        if !out.failed.is_empty() || !out.skipped.is_empty() {
            self.out
                .write(&self.style.dim(&format!("  {PENDING_HINT}")));
        }
    }

    /// replay で戻した宣言に sorry が残っていたら、`:prove` を使えるようにする。
    ///
    /// タクティクの実行中にエンジンが異常終了したときや Ctrl-C を押したとき、証明
    /// していた宣言は replay で環境に戻っている。新しい proofState を取得し直さないと、
    /// 宣言はあるのに `:prove` が「sorry が無い」と表示するだけになり、ユーザーは
    /// `:undo` するしかなくなる。
    ///
    /// 戻した最後の宣言に sorry が無ければ、保留も捨てる。`submit_cmd` と同じく、
    /// 保留するのは直前の宣言の sorry だけである。残すと、前の宣言の proofState で
    /// `:prove` が証明モードを始める。
    fn reattach(&mut self, out: &Replay) {
        self.held = None;
        let Some(src) = out.done.last() else {
            return;
        };
        if out.sorries.is_empty() {
            return;
        }

        self.held = Some(Held {
            sorries: out.sorries.clone(),
            src: src.clone(),
            env: self.eng.env(),
            at: None,
        });
        self.out.write(&self.style.dim(&format!(
            "-- :prove で証明モードを再開できる (sorry {} 個)",
            out.sorries.len()
        )));
    }

    /// 入力した宣言を今のエンジンで再実行する。`:env` の切り替え後と、エンジンの
    /// 再起動で env id が無効になった宣言をテキストから戻すときに使う。
    pub fn replay_into(&mut self, log: &[String]) {
        if log.is_empty() {
            return;
        }

        if self.eng.env().is_none() {
            // ここはユーザーに案内を表示する層。Engine のチェックで出るエラーを
            // そのまま「内部エラー」として表示すると、テキストが残っていることも、
            // 次に何をすればよいかもユーザーに伝わらない。宣言を保留にするのは
            // Engine::replay に任せ、案内だけをここで表示する。
            self.eng.replay(log);
            self.out.write(&self.style.yellow(&format!(
                "環境が無いので、宣言 {} 件を再実行できなかった",
                log.len()
            )));
            self.out
                .write(&self.style.dim(&format!("  {PENDING_HINT}")));
            return;
        }

        let Some(out) = self.guard_quiet(|eng| Ok(eng.replay(log))) else {
            self.out.write(
                &self
                    .style
                    .yellow(&format!("宣言 {} 件を再実行できなかった", log.len())),
            );
            return;
        };

        self.out.write(&self.style.dim(&format!(
            "宣言 {} 件を再実行した (env {})",
            out.done.len(),
            env_text(self.eng.env())
        )));
        self.report_replay(&out);
        self.reattach(&out);
    }

    /// エンジンが異常終了したり中断されたりしたら、再起動して replay する。
    ///
    /// 異常終了した場合は、再起動したうえで `f` を 1 回だけ再実行する。ユーザーが
    /// Ctrl-C で止めた場合は再実行しない (ユーザーは止めたいので)。再起動の replay を
    /// 途中で打ち切ったときも再実行しない。Ctrl-C で止めたならユーザーは止めたいので、
    /// 異常終了したなら同じエンジンに送っても失敗するので。
    ///
    /// 再実行でもエンジンが終了したら、もう一度だけ再起動して、再実行はしない。
    /// 同じ入力でエンジンが毎回異常終了する場合がある。再起動しないと、終了した
    /// プロセスが残り、次の入力もすべて失敗する。
    ///
    /// それ以外のエラー (`NoEnvironment`、`Io`、`Setup`) は「内部エラー」として表示し、
    /// None を返す。
    ///
    /// 異常終了したのに再実行できなかったときは、入力を実行しなかったことを表示する。
    /// 表示しないと、ユーザーは入力が実行されたのかどうか分からない。
    fn guard<T>(&mut self, f: impl Fn(&mut Engine) -> Result<T, EngineFault>) -> Option<T> {
        self.guard_with(f, true)
    }

    /// `guard` と同じだが、入力を実行しなかったことは表示しない。呼び出し元が
    /// 自分で表示するときと、ユーザーの入力ではないものを送るときに使う。
    fn guard_quiet<T>(&mut self, f: impl Fn(&mut Engine) -> Result<T, EngineFault>) -> Option<T> {
        self.guard_with(f, false)
    }

    fn guard_with<T>(
        &mut self,
        f: impl Fn(&mut Engine) -> Result<T, EngineFault>,
        tell: bool,
    ) -> Option<T> {
        let retry = match f(&mut self.eng) {
            Ok(v) => return Some(v),
            Err(EngineFault::Interrupted) => {
                self.out
                    .fail(&self.style.yellow("^C 中断した。エンジンを再起動する…"));
                false
            }
            Err(EngineFault::Died(_)) => {
                self.out
                    .write(&self.style.red("エンジンが異常終了した。再起動する…"));
                true
            }
            Err(e) => {
                self.internal_error(&e);
                return None;
            }
        };

        if self.revive().is_none() {
            if retry && tell {
                self.out
                    .write(&self.style.dim("  入力した行は実行しなかった"));
            }
            return None;
        }

        if retry {
            match f(&mut self.eng) {
                Ok(v) => return Some(v),
                Err(EngineFault::Interrupted) => {
                    self.out
                        .fail(&self.style.yellow("^C 中断した。エンジンを再起動する…"));
                }
                Err(EngineFault::Died(_)) => {
                    self.out.fail(&self.style.red(
                        "再実行してもエンジンが異常終了した。この入力は実行せずに、もう一度再起動する…",
                    ));
                }
                Err(e) => {
                    self.internal_error(&e);
                    return None;
                }
            }
            self.revive();
        }

        None
    }

    /// 想定外のエラーでも、その 1 行のエラーとして扱う。セッションを終了すると
    /// それまでの宣言をすべて失うので、それが一番大きな損失になる。
    fn internal_error(&mut self, e: &EngineFault) {
        let name = match e {
            EngineFault::Setup(_) => "EngineError",
            EngineFault::Died(_) => "EngineDied",
            EngineFault::Interrupted => "Interrupted",
            EngineFault::NoEnvironment(_) => "NoEnvironment",
            EngineFault::Io(_) => "OSError",
        };
        self.out
            .fail(&self.style.red(&format!("内部エラー: {name}: {e}")));
    }

    // -- 完結判定 ---------------------------------------------------------

    /// src が command、term、タクティクの列として読めるかを Lean のパーサに問い合わせる。
    /// 1 回のやりとりで 3 つとも取得する。実行はしない。ユーザー定義の notation も
    /// 認識される。
    ///
    /// guard が結果を返さなかったら None を返す。Ctrl-C で止めたとき、再起動か
    /// 再起動のあとの再実行が止まったとき、内部エラーのときである。呼び出し元は
    /// 入力を送らずに捨てる。問い合わせがエラーになったときと環境が無いときは
    /// `Some(None)` を返す。この 2 つを混ぜると、環境が無いときにも入力を捨てる
    /// ことになる。
    fn parse(&mut self, src: &str) -> Option<Option<Json>> {
        let probe = fill(PARSE_PROBE, &[&lean_str(src)]);
        let got = self.guard_quiet(|eng| eng.query(&probe))?;
        Some(last_json(got.as_deref()).filter(Json::is_object))
    }

    /// 完結したかと、送り方。guard が結果を返さなかったら None。
    fn probe(&mut self, src: &str) -> Option<(State, Kind)> {
        self.parse(src).map(|p| classify(p.as_ref()))
    }

    fn probe_tac(&mut self, src: &str) -> Option<(State, Kind)> {
        self.parse(src).map(|p| classify_tac(p.as_ref()))
    }

    // -- ループから呼ぶもの -----------------------------------------------

    /// 端末から受け取った 1 件を処理する。履歴から呼び出した入力は改行を含む。
    /// true を返したらループを抜ける。
    ///
    /// 想定外の panic でも、その 1 件のエラーとして扱ってセッションを続ける。
    /// セッションを終了するとそれまでの宣言をすべて失うので、それが一番大きな
    /// 損失になる。リクエストを書いてから応答を読むまでのあいだに panic すると、
    /// 読んでいない応答が残って次の応答とずれるので、エンジンを再起動して宣言を
    /// replay する。
    pub fn feed_line(&mut self, line: &str) -> bool {
        match catch_unwind(AssertUnwindSafe(|| self.feed_lines(line))) {
            Ok(quit) => quit,
            Err(payload) => {
                let why = panic_text(payload.as_ref());
                self.out
                    .fail(&self.style.red(&format!("内部エラー: {why}")));
                self.discard();
                self.out.write(&self.style.dim("エンジンを再起動する…"));
                self.revive();
                false
            }
        }
    }

    fn feed_lines(&mut self, line: &str) -> bool {
        // 1 件にまとめた履歴を呼び出すと改行を含む 1 行として返ってくるので、
        // 行に分けて、入力したときと同じ順に feed へ渡す。
        let lines: Vec<&str> = line.split('\n').collect();
        for one in &lines {
            if self.feed(one) {
                return true;
            }
        }

        // 呼び出した複数行は全体で 1 件なので、末尾に空行を渡して確定させる。
        // ブロックが途中なら確定させず、続きの行を待つ。Ctrl-C で捨てた入力は
        // 途中のまま履歴に残るので、呼び出して続きを書けるようにする。
        if lines.len() > 1 && self.ready.is_some() {
            self.feed("")
        } else {
            false
        }
    }

    /// 入力中のブロックを捨てる。Ctrl-C で呼ぶ。
    pub fn discard(&mut self) {
        // 入力した内容は履歴に残す。捨てるのは入力バッファであって、入力の記録
        // ではない。長い宣言の入力を間違えたときに、ユーザーは Ctrl-P で呼び出せる。
        let src = self.buf.join("\n");
        if self.explicit {
            self.remember(&explicit_entry(&src, false));
        } else {
            self.remember(&src);
        }
        self.buf.clear();
        self.ready = None;
        self.explicit = false;
        self.restore_undone();
    }

    /// 入力の終わりで、入力途中のブロックを確定する。空行を入力したときと同じ。
    /// 入力の終わりは、パイプの EOF か、端末の Ctrl-D である。
    /// `:{` が閉じていなければ、`:{` から後ろを捨てて、そのことを表示する。
    ///
    /// 確定は `feed_line` を通すので、panic しても 1 件のエラーとして扱う。
    pub fn end_block(&mut self) {
        if self.explicit {
            self.out
                .fail(&self.style.red(":} が無いので、:{ から後ろは実行しなかった"));
            self.discard();
        } else if !self.buf.is_empty() {
            self.feed_line("");
        }
    }

    pub fn close(&mut self) {
        self.eng.kill();
    }

    /// 1 行受け取る。true を返したらループを抜ける。
    ///
    /// 完結したかはパーサに問い合わせるが、それだけでは足りない。Lean では
    /// `structure P where` や `def f := 1` はそれ自体で完結した command なので、
    /// パーサは「完結した」と返す。それでも次のインデント行は続きになりうる。
    /// そこで次のように判定する:
    ///
    /// * パーサが「途中」と返したら継続行を読む (ブロックを始める)。
    /// * ブロックの中では、インデント行が続く限り読む。空行を受け取ったら確定する。
    ///   パーサが「完結」と返したあとなら、インデントの無い行を受け取っても確定する。
    /// * 確定した直後にインデント行を受け取ったら、直前の入力の続きとして読み直す
    ///   (環境も 1 つ戻す)。
    pub fn feed(&mut self, line: &str) -> bool {
        let step = if self.explicit {
            self.feed_explicit(line)
        } else if self.buf.is_empty() {
            self.feed_first(line)
        } else {
            self.feed_more(line)
        };

        match step {
            Step::Quit => return true,
            Step::Done => return false,
            Step::Probe => {}
        }

        let src = self.buf.join("\n");
        let proving = self.proof.is_some();
        let judged = if proving {
            self.probe_tac(&src)
        } else {
            self.probe(&src)
        };
        let left_proof = proving && self.proof.is_none();
        let Some((state, kind)) = judged.filter(|_| !left_proof) else {
            // 判定を止めた (Ctrl-C) ので、ユーザーは入力を送りたくない。判定の結果が
            // 無いまま送ると、式も宣言として送ることになる。
            //
            // 判定の途中で guard がエンジンの異常終了を検出し、revive が証明モードを
            // 終了したときも送らない。このまま submit すると proof が None なので
            // command として処理され、タクティクの行が宣言として送られて
            // "unexpected identifier; expected command" になる。さらに
            // submit_cmd の clear_pending が reattach で設定した値を消すので、直前に
            // 表示した「:prove で再開できる」も正しくなくなる。
            //
            // 入力した行は送らずに捨て、案内だけを表示する。
            self.discard();
            self.out
                .write(&self.style.dim("  入力した行は実行しなかった"));
            return false;
        };
        if state == State::More {
            self.ready = None;
        } else if block_continues(&self.buf, &src) {
            self.ready = Some(kind); // 完結。ただし続きがありうるので空行を待つ
        } else {
            self.buf.clear();
            self.ready = None;
            self.submit(&src, Some(kind));
        }
        false
    }

    /// `:{ ... :}` の中の行。`:}` を受け取るまで判定せずに buf に追加する。
    fn feed_explicit(&mut self, line: &str) -> Step {
        if line.trim() == ":}" {
            let src = self.buf.join("\n");
            self.buf.clear();
            self.explicit = false;
            if !src.trim().is_empty() {
                // 履歴には `:{` と `:}` を付けて保存する。付けないと、呼び出したときに
                // 行ごとに判定され、空行で区切られる。
                self.remember(&explicit_entry(&src, true));
                self.run(&src, None);
            }
        } else {
            self.buf.push(line.to_string());
        }
        Step::Done
    }

    /// バッファが空のときの 1 行目。
    fn feed_first(&mut self, line: &str) -> Step {
        let s = line.trim();
        if s.is_empty() {
            self.last = None;
            Step::Done
        } else if s == ":{" {
            self.explicit = true;
            self.buf.clear();
            Step::Done
        } else if s.starts_with(':') {
            self.last = None;
            self.remember(s);
            if self.meta(s) { Step::Quit } else { Step::Done }
        } else if continues(line) && self.last.is_some() {
            // 確定した入力の続きだった。直前の入力を取り消して、続きとして読み直す。
            self.rewind();
            let last = self.last.take().expect("last を確かめた");
            self.buf = last.src.lines().map(String::from).collect();
            self.buf.push(line.to_string());
            Step::Probe
        } else {
            self.buf = vec![line.to_string()];
            Step::Probe
        }
    }

    /// ブロックの 2 行目以降。
    fn feed_more(&mut self, line: &str) -> Step {
        if line.trim().is_empty() {
            // 空行で確定
            let src = self.buf.join("\n").trim_end().to_string();
            let kind = self.ready;
            self.buf.clear();
            self.ready = None;
            if !src.trim().is_empty() {
                self.submit(&src, kind);
            }
            Step::Done
        } else if META_LINE.is_match(line) {
            // ブロックの入力をやめる
            let src = self.buf.join("\n");
            // 証明モードの :q は証明をやめるコマンドなので、完結したブロックも送らずに
            // 捨てる。送ると、証明が終わって証明モードを抜けたあとの :q になり、
            // leani が終了する。
            let quitting = self.proof.is_some() && ends_proof(line);
            let kind = self.ready.filter(|_| !quitting);
            self.buf.clear();
            self.ready = None;
            match kind {
                Some(kind) => self.submit(&src, Some(kind)),
                None => {
                    self.remember(&src);
                    self.restore_undone();
                    self.out
                        .write(&self.style.dim("-- 入力が途中だったので捨てた"));
                    self.last = None;
                }
            }
            if self.feed(line) {
                Step::Quit
            } else {
                Step::Done
            }
        } else if self.ready.is_some() && !continues(line) {
            // 確定済みのブロックのあとにインデントの無い行を受け取った。
            // ブロックを送ってから、その行を読み直す
            let src = self.buf.join("\n");
            let kind = self.ready;
            self.buf.clear();
            self.ready = None;
            self.submit(&src, kind);
            if self.feed(line) {
                Step::Quit
            } else {
                Step::Done
            }
        } else {
            self.buf.push(line.to_string());
            Step::Probe
        }
    }

    /// 直前の入力を取り消して、続きを書けるようにする。
    fn rewind(&mut self) {
        let Some(last) = self.last.as_ref() else {
            return;
        };
        if !last.advanced {
            return;
        }
        // 書き直しをやめたときに戻せるよう保存しておく
        // (Ctrl-C / ブロックの入力をやめたとき)。
        if last.proof {
            // 証明モードのタクティクは環境を進めていない。証明モードが終了していても、
            // ここで宣言を pop してはいけない (直前の実際の宣言が消える)。
            if let Some(proof) = self.proof.take() {
                self.proof = tactic_undo(&proof).or_else(|| Some(proof.clone()));
                self.undone = Some(Rewound::Tactic(proof));
            }
            return;
        }
        // 取り消した宣言の sorry の保留も、今の環境のものではなくなるので一緒に保存する。
        let undone = self.eng.pop_decl();
        self.undone = Some(Rewound::Decl(undone, self.held.take()));
    }

    /// rewind で取り消したものを戻す。書き直さずにやめたときに呼ぶ。
    pub fn restore_undone(&mut self) {
        match self.undone.take() {
            None => {}
            Some(Rewound::Tactic(proof)) => {
                // 保存しているあいだにエンジンが再起動されたら、保存した proofState は
                // 前のプロセスのものなので戻さない。証明モードが終了していたら、
                // 終了した証明モードを戻すことになるので、これも戻さない。
                if proof.generation == self.eng.generation() && self.proof.is_some() {
                    self.proof = Some(proof);
                }
            }
            Some(Rewound::Decl(undone, held)) => self.restore_decl(undone, held),
        }
    }

    /// rewind で取り消した宣言を戻す。
    fn restore_decl(&mut self, undone: Undone, held: Option<Held>) {
        if self.eng.push_decl(undone.clone()) {
            self.held = held;
            return;
        }
        // 保存しているあいだにエンジンが再起動された。保存した env id は無効に
        // なっているので設定できない。テキストから再実行する。
        if let Some(src) = undone.src {
            self.restore_src(src);
        }
    }

    /// 取り消した宣言を、再起動したエンジンにテキストから戻す。
    ///
    /// 再起動の再実行を打ち切って保留が残っていたら、実行せずに保留の後ろに
    /// 並べる。取り消した宣言は保留の宣言より後ろにあったので、先に実行すると
    /// 順番が変わる。ユーザーが Ctrl-C で再実行を止めたときは、先に実行すると、
    /// 止めた再実行を続けることにもなる。
    fn restore_src(&mut self, src: String) {
        if self.eng.unplayed().is_empty() {
            self.replay_into(&[src]);
            return;
        }
        self.out.write(&self.style.yellow(&format!(
            "再実行しなかった宣言: {}",
            head_line(&src, HEAD_WIDTH)
        )));
        self.out
            .write(&self.style.dim(&format!("  {PENDING_HINT}")));
        self.eng.defer(src);
    }

    // -- 送信 -------------------------------------------------------------

    /// 完結した入力を履歴に追加し、送って結果を出す。
    fn submit(&mut self, src: &str, kind: Option<Kind>) {
        // 送れるかを確認する前に履歴に追加する。エンジンが異常終了しているときこそ、
        // ユーザーが入力を呼び出せる必要がある。
        self.remember(src);
        self.run(src, kind);
    }

    /// エンジンに環境が無ければ、次にすることを表示して true を返す。
    ///
    /// boot か再起動に失敗したエンジンには環境が無い。送れば `send_cmd` が
    /// `NoEnvironment` を返し、`query` は答えが無かったことにするが、ユーザーに必要なのは
    /// エラーの名前や「見つからない」ではなく次に何をすればよいかなので、送る前に
    /// 確かめて案内を表示する。
    fn no_env(&mut self) -> bool {
        if self.eng.env().is_some() {
            return false;
        }
        self.out.fail(
            &self
                .style
                .red("エンジンが使えない。:restart で再起動できる"),
        );
        true
    }

    /// 完結した入力を送って結果を出す。履歴には追加しない。
    fn run(&mut self, src: &str, kind: Option<Kind>) {
        if only_comments(src) {
            // コメントだけの入力を送ると、Lean は unexpected end of input を返す。
            // ファイルに書いたコメントと同じく、何もしない。
            return;
        }

        if self.no_env() {
            return;
        }

        if self.proof.is_some() {
            self.undone = None; // 書き直しが確定した。もう戻さない
            self.tactic(src);
            return;
        }

        let kind = match kind {
            Some(kind) => Some(kind),
            None => self.probe(src).map(|(_, kind)| kind),
        };
        let Some(kind) = kind else {
            // 判定を止めた (Ctrl-C) ので送らない。書き直しも確定していないので、
            // 取り消した宣言を戻す。guard が再起動したので世代が違い、restore_undone は
            // 宣言をテキストから再実行する。
            self.discard();
            self.out
                .write(&self.style.dim("  入力した行は実行しなかった"));
            return;
        };
        self.undone = None; // 書き直しが確定した。もう戻さない

        let t0 = Instant::now();
        self.last = None;
        let sent = match kind {
            Kind::Term => self.submit_term(src),
            Kind::Cmd | Kind::Tac => self.submit_cmd(src),
        };
        if sent {
            self.timing(t0);
        }
    }

    /// 式として `#eval` に包んで送る。環境は進めない。
    fn submit_term(&mut self, src: &str) -> bool {
        let mut is_do = starts_with_do(src);
        let mut head = "";
        let mut col: usize = 2;
        let Some(mut resp) = self.send_eval("", col, src) else {
            return false;
        };

        let mut errs = errors(&resp);
        let mut blob = error_blob(&errs);

        // `(← e)` は do の中でしか書けないので、do の外では必ずエラーになる。
        // このエラーのときだけ do で包み直すので、ほかの入力の意味は変わらない。
        // 元の行の相対的なインデントを保つため、`do` は前の行に置く。
        if !errs.is_empty() && !is_do && nested_action(&blob) {
            is_do = true;
            head = " do";
            col = 4;
            let Some(again) = self.send_eval(head, col, src) else {
                return false;
            };
            resp = again;
            errs = errors(&resp);
            blob = error_blob(&errs);
        }

        // `do` を単体で書くと、Lean は最初の action からモナドを決めてしまう
        // (IO.getEnv なら BaseIO)。GHCi と同じく IO として読み直す。
        if !errs.is_empty() && is_do && blob.contains("BaseIO") {
            let retry = format!(
                "#eval show IO _ from{head}\n{}",
                indent_code(src, &" ".repeat(col))
            );
            let again = self.guard(|eng| eng.send_cmd(&retry, false));
            if let Some(again) = again {
                if panic_check(self.out.as_mut(), self.style, &again) {
                    return false;
                }
                if !has_error(&again) {
                    render(self.out.as_mut(), self.style, &again, src, 1, col_off(col));
                    self.last = Some(last_term(src));
                    return true;
                }
            }
        }

        // 評価できない式でも、型だけは表示したほうが親切。
        let reason = if errs.is_empty() {
            None
        } else {
            not_evaluable_reason(&blob)
        };
        if let Some(reason) = reason {
            let check = format!("#check{head}\n{}", indent_code(src, &" ".repeat(col)));
            let out = self.guard(|eng| eng.query(&check)).flatten();
            if let Some(out) = out.filter(|s| !s.is_empty()) {
                self.out.write(out.trim_end());
                self.out
                    .write(&self.style.dim(&format!("-- {reason}。型だけを表示した")));
                self.last = Some(last_term(src));
                return true;
            }
        }

        render(self.out.as_mut(), self.style, &resp, src, 1, col_off(col));
        self.last = Some(last_term(src));
        true
    }

    /// `#eval` に包んで送る。エンジンが使えなくなったか PANIC したら None。
    fn send_eval(&mut self, head: &str, col: usize, src: &str) -> Option<Json> {
        let wrapped = format!("#eval{head}\n{}", indent_code(src, &" ".repeat(col)));
        let resp = self.guard(|eng| eng.send_cmd(&wrapped, false))?;
        if panic_check(self.out.as_mut(), self.style, &resp) {
            None
        } else {
            Some(resp)
        }
    }

    /// command としてそのまま送る。エラーが無ければ環境を 1 つ進める。
    fn submit_cmd(&mut self, src: &str) -> bool {
        let env_before = self.eng.env();
        let Some(resp) = self.guard(|eng| eng.send_cmd(src, false)) else {
            return false;
        };
        if panic_check(self.out.as_mut(), self.style, &resp) {
            return false;
        }

        // `#eval` や `#check` だけの入力は宣言ではないので、環境を進めず log にも
        // 残さない。残すと、再起動のたびに実行し直し、:undo と :save が宣言として扱う。
        let advanced = !has_error(&resp) && resp.get("env").is_some() && !only_queries(src);
        if advanced {
            self.eng.accept(&resp, src);
        }
        render(self.out.as_mut(), self.style, &resp, src, 0, 0);

        let found = sorries(&resp);
        self.clear_pending();
        if !found.is_empty() && advanced {
            // エラーになった宣言の sorry は保留しない。sorry を証明で置き換えても
            // 同じエラーで失敗するだけで、置き換えに失敗した直後に「sorry 1 個」
            // と表示してから「sorry 2 個」と表示し直すことになる。
            self.held = Some(Held {
                sorries: found.to_vec(),
                src: src.to_string(),
                env: self.eng.env(),
                at: None,
            });
            self.out.write(&self.style.dim(&format!(
                "-- :prove で証明モードを始められる (sorry {} 個)",
                found.len()
            )));
        }

        self.last = Some(Last {
            src: src.to_string(),
            advanced,
            proof: false,
            env_before,
        });
        true
    }

    /// sorry に関する保留中の状態を捨てる。環境が変わると proofState は無効。
    fn clear_pending(&mut self) {
        self.held = None;
    }

    fn timing(&mut self, t0: Instant) {
        if self.show_time {
            self.out.write(
                &self
                    .style
                    .dim(&format!("({:.2}s)", t0.elapsed().as_secs_f64())),
            );
        }
    }
}

/// エンジンを作って起点の環境を作る。起動時と `:env` の切り替えで使う。
///
/// `hook` はテストの差し込み口で、作った `Engine` に移す。boot に失敗したら `hook`
/// に戻し、プロセスを終了させた `Engine` も返す。Engine を作った時点で repl の
/// プロセスは起動しているので、呼び出し元が捨てる前に終了させておく (Drop も kill
/// するが、意図を書いておく)。
fn boot_engine(
    ctx: &Ctx,
    cfg: EnvConfig,
    hook: &mut Option<ExchangeHook>,
    out: &mut dyn Output,
    style: Style,
) -> Result<Engine, (EngineFault, Option<Box<Engine>>)> {
    let mut eng = match Engine::new(ctx, cfg, &mut ToOutput(out)) {
        Ok(eng) => eng,
        Err(e) => return Err((e, None)),
    };
    eng.set_hook(hook.take());
    if let Some(warning) = eng.warning() {
        out.write(&style.yellow(warning));
    }
    let t0 = Instant::now();
    if let Err(e) = eng.boot() {
        *hook = eng.take_hook();
        eng.kill();
        return Err((e, Some(Box::new(eng))));
    }
    out.write(&style.dim(&format!(
        "leani: {} / {} / {:.1}s",
        eng.toolchain(),
        eng.cfg(),
        t0.elapsed().as_secs_f64()
    )));
    Ok(eng)
}

/// 失敗の理由。空なら「理由は分からない」。
fn reason(e: &EngineFault) -> String {
    match e.to_string() {
        s if s.is_empty() => "理由は分からない".to_string(),
        s => s,
    }
}

/// 標準入力と標準出力が端末のときだけ履歴を持つ。履歴のディレクトリが無ければ作る。
/// 作れなくても履歴が残らないだけなので、エラーは無視する。
fn history_for(ctx: &Ctx) -> Option<BlockHistory> {
    if !ctx.tty || !ctx.stdin_tty {
        return None;
    }
    if let Some(dir) = Path::new(&ctx.hist).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    Some(BlockHistory::new(&ctx.hist))
}

/// 報告に使う宣言の先頭行の幅。
const HEAD_WIDTH: usize = 60;

/// panic のメッセージ。`panic!` の引数は `&str` か `String` で届く。
fn panic_text(payload: &(dyn Any + Send)) -> String {
    match (
        payload.downcast_ref::<&str>(),
        payload.downcast_ref::<String>(),
    ) {
        (Some(s), _) => (*s).to_string(),
        (_, Some(s)) => s.clone(),
        _ => "panic".to_string(),
    }
}

/// JSON の配列のうち文字列だけを取り出す。配列でなければ空。
fn list_of_strings(v: &Json) -> Vec<String> {
    v.as_array().map_or_else(Vec::new, |xs| {
        xs.iter()
            .filter_map(Json::as_str)
            .map(String::from)
            .collect()
    })
}

/// `env {n}` の表示。環境が無ければ `None`。
fn env_text(env: Option<i64>) -> String {
    match env {
        Some(n) => n.to_string(),
        None => "None".to_string(),
    }
}

/// エラーのメッセージをつないだもの。評価できない理由の判定に使う。
fn error_blob(errs: &[&Json]) -> String {
    errs.iter()
        .map(|m| text(m, "data").unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `#eval` に包んだ分の桁のずれ。
fn col_off(col: usize) -> i64 {
    i64::try_from(col).unwrap_or(0)
}

/// 式の評価は環境を進めない。
fn last_term(src: &str) -> Last {
    Last {
        src: src.to_string(),
        advanced: false,
        proof: false,
        env_before: None,
    }
}

/// 証明モードのタクティク。`advanced` は proofState を進めたか (取り消すべきか)。
fn last_tactic(src: &str, advanced: bool) -> Last {
    Last {
        src: src.to_string(),
        advanced,
        proof: true,
        env_before: None,
    }
}
