//! `:` で始まるコマンド (副作用)。
//!
//! `Repl::meta` が `:` で始まる行を受け取り、コマンドの名前で分けて実行する。証明モードの
//! コマンド (`:script` `:undo` `:done` など) は `meta` が先に `proof_meta` に渡す。
//! `Repl` のフィールドは親の `repl` モジュールにあり、ここでは `impl Repl` の続きとして
//! メソッドを書く。

use std::path::Path;

use leani_core::abbrev::{abbrev_lookup, abbrev_table};
use leani_core::pure::{
    INIT_BEGIN, abspath, added_lines, expand_home, indent_code, loogle_text, save_body, undo_count,
};
use leani_core::queries::{DOC_QUERY, fill};
use leani_core::switch::{self, Booted, Next, Switch};
use leani_core::types::{EngineFault, Json, SearchError};
use leani_read::config::{env_names, has_env, load_config, problem, resolve};

use super::{HELP, Repl, ToOutput, boot_engine, env_text, reason};
use crate::boot::prepare;
use crate::engine::{Engine, ExchangeHook, strerror};
use crate::show::{columns, render};

impl Repl {
    /// `:` で始まる行を処理する。true を返したらループを抜ける。
    pub(super) fn meta(&mut self, line: &str) -> bool {
        if let Some(rest) = line.strip_prefix(":!") {
            self.out.shell(rest.trim());
            // 子プロセスは同じプロセスグループにいるので、Ctrl-C の SIGINT は leani にも
            // 届く。止めたいのは子プロセスだけ。フラグをここで消して、ループが入力中の
            // ブロックを捨てないようにする。
            if self.take_interrupt() {
                self.out.write("^C");
            }
            return false;
        }

        let mut parts = line.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").get(1..).unwrap_or("");
        let arg = parts.next().unwrap_or("").trim().to_string();

        // 証明モード専用のコマンドを先に確認する。該当しなければ通常のコマンドとして
        // 処理する (:t などは証明中でも使える)。
        if self.proof_meta(cmd, &arg) {
            return false;
        }

        match cmd {
            "q" | "quit" => return true,
            "?" | "h" | "help" => self.out.put(HELP),
            "t" | "type" => self.cmd_type(&arg),
            "i" | "info" => self.cmd_info(&arg),
            "p" | "print" => self.cmd_print(&arg),
            "loogle" => self.cmd_loogle(&arg),
            "abbrev" => self.cmd_abbrev(&arg),
            "goals" | "g" => self.show_pending(),
            "script" | "done" => self.out.write(&self.style.dim("証明モードではない")),
            "prove" => self.prove(&arg),
            "time" => self.cmd_time(&arg),
            "restart" => {
                self.revive();
            }
            "l" | "load" => self.load(&arg, true),
            "r" | "reload" => match self.eng.loaded().map(str::to_string) {
                Some(path) => self.load(&path, true),
                None => self.reset(),
            },
            "reset" => self.reset(),
            "undo" => self.cmd_undo(&arg),
            "save" => self.cmd_save(&arg),
            "env" => self.cmd_env(&arg),
            _ => self
                .out
                .fail(&self.style.red(&format!("不明なコマンド: :{cmd}  (:help)"))),
        }
        // :env で元の環境にも戻れなければ、環境が無いので続けない。
        self.lost.is_some()
    }

    /// 実行時間の表示を、引数が無ければ切り替え、on か off ならその設定にする。
    fn cmd_time(&mut self, arg: &str) {
        let on = match arg {
            "" => !self.show_time,
            "on" => true,
            "off" => false,
            _ => {
                self.out
                    .fail(&self.style.red(":time には on か off を付ける"));
                return;
            }
        };
        self.show_time = on;
        let state = if on { "on" } else { "off" };
        self.out
            .write(&self.style.dim(&format!("実行時間の表示: {state}")));
    }

    /// `:undo` の引数を取り消す件数にする。引数が無ければ 1。数でなければ表示して None を返す。
    pub(super) fn undo_arg(&mut self, arg: &str) -> Option<usize> {
        let n = undo_count(arg);
        if n.is_none() {
            self.out
                .fail(&self.style.red(&format!(":undo には数が必要: {arg}")));
        }
        n
    }

    /// 略記の一覧を表示する。引数が記号ならその記号の略記、それ以外なら引数で始まる
    /// 略記。長くなるので pager に出す。
    fn cmd_abbrev(&mut self, arg: &str) {
        let pairs = abbrev_lookup(arg);
        if pairs.is_empty() {
            let what = if arg.is_ascii() {
                "で始まる"
            } else {
                "を入力する"
            };
            self.out
                .write(&self.style.dim(&format!("{arg} {what}略記は無い")));
            return;
        }
        self.out.page(&abbrev_table(&pairs, columns()));
    }

    /// `#check` で式の型を表示する。
    fn cmd_type(&mut self, arg: &str) {
        if arg.is_empty() {
            self.out.fail(&self.style.red(":t には式が必要"));
            return;
        }
        if self.no_env() {
            return;
        }
        let check = format!("#check\n{}", indent_code(arg, "  "));
        match self.guard(|eng| eng.query(&check)).flatten() {
            Some(out) if !out.is_empty() => self.out.write(out.trim_end()),
            _ => self.out.fail(&self.style.red("型を取得できなかった")),
        }
    }

    /// 名前の型と docstring を表示する。
    fn cmd_info(&mut self, arg: &str) {
        if arg.is_empty() {
            self.out.fail(&self.style.red(":i には名前が必要"));
            return;
        }
        if self.no_env() {
            return;
        }
        let check = format!("#check @{arg}");
        match self.guard(|eng| eng.query(&check)).flatten() {
            Some(out) if !out.is_empty() => self.out.write(out.trim_end()),
            _ => self.out.fail(&self.style.red(&format!("不明: {arg}"))),
        }
        let query = fill(DOC_QUERY, &[arg, arg]);
        let doc = self.guard(|eng| eng.query(&query)).flatten();
        if let Some(doc) = doc.as_deref().map(str::trim)
            && !doc.is_empty()
        {
            self.out.write(&self.style.dim(doc));
        }
    }

    /// `#print` で定義を表示する。
    fn cmd_print(&mut self, arg: &str) {
        if arg.is_empty() {
            self.out.fail(&self.style.red(":p には名前が必要"));
            return;
        }
        if self.no_env() {
            return;
        }
        let print = format!("#print {arg}");
        if let Some(resp) = self.guard(|eng| eng.send_cmd(&print, false)) {
            // エンジンが返す桁は `#print ` を含むので、その分を引いて入力した名前に合わせる。
            let shift = i64::try_from("#print ".len()).unwrap_or(0);
            render(self.out.as_mut(), self.style, &resp, arg, 0, shift);
        }
    }

    /// loogle に問い合わせる。エンジンは操作しないので、環境は変わらない。
    fn cmd_loogle(&mut self, arg: &str) {
        if arg.is_empty() {
            self.out.fail(
                &self
                    .style
                    .red(":loogle には名前か型のパターンが必要  (例: |- ?a + ?b = ?b + ?a)"),
            );
            return;
        }
        match self.ask_loogle(arg) {
            Ok(got) => self
                .out
                .write(&loogle_text(&got, 10, columns(), self.style)),
            Err(e) => self
                .out
                .fail(&self.style.red(&format!("loogle の検索に失敗した: {e}"))),
        }
    }

    /// loogle に問い合わせているあいだ、メッセージを 1 行表示する。
    ///
    /// 重いパターンだと loogle の処理に 20 秒近くかかる。何も表示しないと leani が
    /// 止まったように見える。成功しても失敗しても、次の出力を表示する前にこの行を消す。
    fn ask_loogle(&mut self, query: &str) -> Result<Json, SearchError> {
        if !self.ctx.tty {
            return self.search.loogle(query);
        }
        self.out.put(&self.style.dim("loogle に問い合わせている…"));
        let got = self.search.loogle(query);
        self.out.put("\r\x1b[K");
        got
    }

    /// 引数が無ければ今の環境を表示し、名前を渡すとその環境で再起動する。
    fn cmd_env(&mut self, arg: &str) {
        if arg.is_empty() {
            self.show_env();
            return;
        }
        let conf = match load_config(&self.ctx.config) {
            Ok(conf) => conf,
            Err(e) => {
                self.out.fail(&self.style.red(&e.to_string()));
                return;
            }
        };
        // 設定に無い名前のときだけ、今の環境の名前と比べる。ほかのエラー (書けないキーや
        // 値の型の間違い) を「すでに」で隠さない。
        let listed = has_env(&conf, arg);
        let target = match resolve(&self.ctx, Some(arg), None, &[], &conf) {
            Ok(target) => target,
            Err(_) if !listed && arg == self.eng.cfg().name => {
                // -p から推測した環境のように、設定に無い環境で起動したとき。
                self.out.write(&self.style.dim(&format!("すでに {arg}")));
                return;
            }
            Err(e) => {
                self.out.fail(&self.style.red(&e.to_string()));
                return;
            }
        };
        // 名前ではなく設定全体で比べる。-i を付けて起動した環境と、-p から推測した
        // 環境は、設定にある同じ名前の環境と import やプロジェクトが違う。
        if target == *self.eng.cfg() {
            self.out.write(&self.style.dim(&format!("すでに {arg}")));
            return;
        }

        // 今のエンジンを終了させる前に準備を済ませる。
        let why = match problem(&self.ctx, &target) {
            Some(why) => Some(why),
            None => prepare(&self.ctx, &mut ToOutput(self.out.as_mut()), &target)
                .err()
                .map(|e| e.to_string()),
        };
        if let Some(why) = why {
            self.out.fail(&self.style.red(&why)); // 今のエンジンは終了させない
            return;
        }

        let keep = self.show_time;
        let prev = self.eng.loaded().map(str::to_string);
        let back = self.eng.cfg().clone();
        // 入力した宣言も新しいエンジンに引き継ぐ。:l したファイルの内容は preload で
        // 戻るが、対話で入力した宣言は新しい Engine には含まれていない。起動後に
        // 再実行する。
        // 保留中の宣言も引き継ぐ。捨てると、直前に「保留にした」と表示した宣言が
        // :env で何も表示されずに消える。新しい環境ならエラーなく実行
        // できることもある (import が増える方向の切り替え)。失敗したらまた保留に戻る。
        let mut log = self.eng.log().to_vec();
        log.extend_from_slice(self.eng.unplayed());
        let mut hook = self.eng.take_hook();
        self.eng.kill();

        // 最初に切り替え先を起動する。起動の結果ごとに次に何をするかは switch::on_boot が
        // 決める。ここでは、決まったことを実行して表示するだけにする。
        let mut now = Switch::Target { to: target, back };
        let eng = loop {
            let name = now.booting().name.clone();
            let got = match boot_engine(
                &self.ctx,
                now.booting().clone(),
                &mut hook,
                self.out.as_mut(),
                self.style,
            ) {
                Ok(eng) => Booted::Ok(eng),
                Err((EngineFault::Interrupted, dead)) => {
                    Booted::Interrupted((EngineFault::Interrupted, dead))
                }
                Err(failed) => Booted::Failed(failed),
            };
            match switch::on_boot(now, got) {
                Next::Install(eng) => break eng,
                Next::GoBack {
                    failed: (e, dead),
                    next,
                } => {
                    // import が成功するかは boot するまで分からない。元の環境に戻す。
                    self.keep_failed(dead);
                    self.out.fail(
                        &self
                            .style
                            .red(&format!("{arg} で起動できなかった: {}", reason(&e))),
                    );
                    self.out
                        .write(&self.style.dim(&format!("  {} に戻る", next.booting().name)));
                    now = next;
                }
                Next::Suspend((_, dead)) => {
                    // 戻るのを Ctrl-C で中断した。環境は無いが理由も無いので、
                    // :restart の中断と同じく、宣言を保留にしてセッションを続ける。
                    // 古いエンジンを残す。:l したファイルと init を持っているのは
                    // 古いエンジンなので、:restart がそれを読み込み直せる。
                    self.out.write(&self.style.yellow(&format!(
                        "^C {name} に戻るのを中断した。:restart でやり直せる"
                    )));
                    self.keep_failed(dead);
                    self.lose_engine(None, hook);
                    self.eng.carry(log);
                    self.show_time = keep;
                    return;
                }
                Next::Lose((e, dead)) => {
                    // 環境が無いまま続けても、どの入力もエラーになるだけなので、
                    // leani は終了する。
                    self.lost = Some(format!("{name} にも戻れなくなった: {e}"));
                    self.lose_engine(dead, hook);
                    return;
                }
            }
        };
        self.install(eng, prev.as_deref());

        // 切り替えが成功しても元の環境に戻っても、対話で入力した宣言は新しい
        // エンジンには無い。どちらの場合も、ここで 1 回だけ再実行する。
        self.replay_into(&log);
        self.show_time = keep;
    }

    /// `:env` で元の環境にも戻れなかったあとの後始末。
    ///
    /// `dead` があれば、終了させた古いエンジンを、環境の無い `dead` に入れ替える。
    /// 古いエンジンは宣言の記録を持ったままなので、入れ替えて状態のつじつまを合わせる。
    /// `dead` が無ければ古いエンジンを残す。差し込み口は残ったエンジンに戻す。
    fn lose_engine(&mut self, dead: Option<Box<Engine>>, hook: Option<ExchangeHook>) {
        if let Some(dead) = dead {
            self.eng = *dead;
        }
        self.eng.set_hook(hook);
        self.forget();
    }

    /// boot に失敗して終了させたエンジンを、テストが確かめられるように残す。
    #[cfg(feature = "testing")]
    fn keep_failed(&mut self, dead: Option<Box<Engine>>) {
        self.failed.extend(dead.map(|b| *b));
    }

    #[cfg(not(feature = "testing"))]
    fn keep_failed(&mut self, _dead: Option<Box<Engine>>) {}

    /// 今の環境と、設定にある切り替え先を表示する。
    fn show_env(&mut self) {
        let cfg = self.eng.cfg();
        let project = cfg.project.as_deref().unwrap_or("Lake プロジェクト無し");
        self.out
            .write(&self.style.dim(&format!("{cfg}: {project}")));
        self.out.write(&self.style.dim(&format!(
            "env {} (base {}, 宣言 {} 件)",
            env_text(self.eng.env()),
            env_text(self.eng.base()),
            self.eng.log().len()
        )));
        let names =
            load_config(&self.ctx.config).and_then(|conf| env_names(&conf, &self.ctx.config));
        match names {
            Ok(names) if names.is_empty() => {}
            Ok(names) => self.out.write(
                &self
                    .style
                    .dim(&format!("切り替え先: {}  (:env <name>)", names.join(" "))),
            ),
            Err(e) => self.out.fail(&self.style.red(&e.to_string())),
        }
    }

    /// 直前の n 件の宣言を取り消す。
    fn cmd_undo(&mut self, arg: &str) {
        let Some(n) = self.undo_arg(arg) else {
            return;
        };
        // 宣言の数より多く繰り返しても、取り消すものは無い。
        for _ in 0..n.min(self.eng.log().len()) {
            self.eng.pop_decl();
        }
        self.clear_pending();
        self.out
            .write(&self.style.dim(&format!("env {}", env_text(self.eng.env()))));
    }

    /// 実行した宣言を .lean ファイルとして書き出す。
    ///
    /// repl には環境を pickle する機能もあるが、unpickle した環境で #eval すると
    /// Lean のコンパイラが PANIC する (コンパイラの状態が pickle に含まれない)。
    /// ソースで保存しておけば編集もできるし、lean でそのまま実行できる。
    fn cmd_save(&mut self, arg: &str) {
        let Some(path) = abspath(arg, &self.ctx.home, &self.ctx.cwd) else {
            self.out.fail(&self.style.red(":save にはファイル名が必要"));
            return;
        };

        let srcs = self.eng.sources();
        let orphans = self.eng.unplayed().to_vec();
        if srcs.is_empty() && orphans.is_empty() {
            self.out.fail(&self.style.red("保存する宣言が無い"));
            return;
        }

        if std::fs::symlink_metadata(&path).is_ok() && !self.saved.contains(&path) {
            // パスの入力を間違えたときに、プロジェクトのソースを上書きしないようにする。同じパスへの
            // 2 回目以降の :save は上書きする。`exists` はリンク先を見るので、リンク先の
            // 無いシンボリックリンクを「無い」と判定してしまう。
            self.out
                .fail(&self.style.red(&format!("すでにある: {path}")));
            self.out
                .write(&self.style.dim("  ファイルを消すか、別の名前を指定する"));
            return;
        }

        // 起動時と同じヘッダを書く。設定の import だけだと lean で直接実行したときに
        // エラーになる (leani は起動時と :l のときに import Lean を自分で追加する)。
        // :l したファイルの import も追加する (save_header)。
        let body = save_body(&srcs, &orphans);
        let file = format!("{}\n{body}\n", self.eng.save_header());
        if let Err(e) = std::fs::write(&path, file) {
            self.out.fail(
                &self
                    .style
                    .red(&format!("書き出せなかった: {}", strerror(&e))),
            );
            return;
        }

        // init の内容は入力した宣言ではないので数えない。
        let count = srcs.iter().filter(|s| !s.starts_with(INIT_BEGIN)).count();
        self.saved.insert(path.clone());
        self.out.write(
            &self
                .style
                .dim(&format!("宣言 {count} 件を書き出した: {path}")),
        );
        self.out.write(&self.style.dim(&format!("-- :l {path}")));
    }

    /// ファイルを読み込んで環境を作り直す。`announce` が偽なら成功の表示を出さない。
    pub fn load(&mut self, path: &str, announce: bool) {
        if path.is_empty() {
            self.out.fail(&self.style.red("ファイル名が必要"));
            return;
        }

        let path = expand_home(path, &self.ctx.home);
        // ディレクトリのように読めないものは、下の read_to_string が理由を表示する。
        if !Path::new(&path).exists() {
            self.out
                .fail(&self.style.red(&format!("ファイルが無い: {path}")));
            return;
        }

        let src = match std::fs::read_to_string(&path) {
            Ok(src) => src,
            Err(e) => {
                let why = strerror(&e);
                self.out
                    .fail(&self.style.red(&format!("読めない: {path} ({why})")));
                return;
            }
        };

        // 読み込みが成功すると保留は捨てられる。
        let left = self.eng.unplayed().len();
        // base 環境が変わるので、補完のキャッシュは使えなくなる。
        self.comp_cache.clear();
        let Some(out) = self.guard(|eng| eng.load_file(&path, Some(&src))) else {
            return;
        };

        // エンジンに送ったソースには import の行を足してある。エラーの行番号を
        // ファイルの中の行番号に合わせる。
        let shift = added_lines(&src, &out.src);
        render(self.out.as_mut(), self.style, &out.resp, &src, shift, 0);
        if let Some(note) = &out.note {
            self.out.write(&self.style.yellow(note));
        }
        if out.bad {
            self.out
                .fail(&self.style.red(&format!("読み込めなかった: {path}")));
            return;
        }

        // 環境がすべて置き換わるので、前の環境の proofState は使えない。
        self.proof = None;
        self.last = None;
        self.undone = None;
        self.clear_pending();
        if announce {
            self.out.write(&self.style.dim(&format!(
                "読み込んだ: {path} (env {})",
                env_text(self.eng.env())
            )));
        }
        if left > 0 {
            // :reset と同じく、何も表示せずに捨てるとユーザーが気付けない。
            self.out
                .write(&self.style.dim(&format!("  保留中の宣言 {left} 件も捨てた")));
        }
    }

    /// 宣言をすべて取り消して、起点の環境に戻す。
    fn reset(&mut self) {
        // 保留も捨てる。残すと、:reset で消したはずの宣言が次の :restart で戻ってくる。
        let left = match self.eng.reset() {
            Ok(left) => left,
            Err(_) => {
                // 起点の環境が無い (boot に失敗した)。env を設定し直しても、repl がどの入力にも
                // "Unknown environment." しか返さない状態になり、保留中の宣言だけが消える。
                self.out.fail(
                    &self
                        .style
                        .red("元になる環境が無い。:restart で再起動できる"),
                );
                return;
            }
        };
        self.proof = None;
        self.last = None;
        self.clear_pending();
        self.out.write(
            &self
                .style
                .dim(&format!("env {} に戻した", env_text(self.eng.env()))),
        );
        if left > 0 {
            self.out
                .write(&self.style.dim(&format!("  保留中の宣言 {left} 件も捨てた")));
        }
    }
}
