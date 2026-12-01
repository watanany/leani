//! 送り方のラベル、入力の状態、証明モードの状態、エラー (純粋)。
//!
//! repl の応答は `serde_json::Value` のまま扱い、struct にはしない。キーが無い、
//! 型が違うといった応答でも、読む箇所で既定値に置き換えて先に進む (docs/decisions.md の
//! 「不採用: repl の応答を struct で検証する」)。

use thiserror::Error;

/// repl の応答 1 つ、またはパーサの応答。
pub type Json = serde_json::Value;

/// 入力をエンジンにどう送るか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// command としてそのまま送る。
    Cmd,
    /// 項なので `#eval` に包んで送る。
    Term,
    /// 証明モードのタクティク。
    Tac,
}

/// 入力の状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Complete,
    More,
    /// パースできない。そのまま送って Lean にエラーを出させる。
    Err,
}

/// 証明モードの状態。タクティクを進めたり取り消したりするときは、新しい `Proof` を作る
/// (`pure::tactic_step` と `pure::tactic_undo`)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// repl 側の proofState。
    pub state: i64,
    pub goals: Vec<String>,
    /// この proofState を作ったエンジンの世代。
    pub generation: u64,
    pub script: Vec<String>,
    /// `:undo` 用。タクティクを実行する前の proofState とゴール。ゴールも戻さないと、
    /// `:undo` のあとの `:goals` が取り消したタクティクのあとのゴールを表示する。
    pub stack: Vec<(i64, Vec<String>)>,
}

impl Proof {
    /// タクティクをまだ 1 つも実行していない状態。
    pub fn new(state: i64, goals: Vec<String>, generation: u64) -> Self {
        Proof {
            state,
            goals,
            generation,
            script: Vec::new(),
            stack: Vec::new(),
        }
    }
}

/// Repl が表示を出す先。端末に出す実装と、テストで文字列にためる実装がある。
pub trait Output: Send {
    /// 改行を付けずに表示を出す。
    fn put(&mut self, text: &str);

    /// 普通の表示を 1 行出す。
    fn write(&mut self, text: &str) {
        self.put(text);
        self.put("\n");
    }

    /// エラーを出す。
    fn fail(&mut self, text: &str);

    /// `:!` で shell のコマンドを実行し、その出力を表示する。
    fn shell(&mut self, cmd: &str);

    /// 長くなることがある表示 (`:abbrev` の一覧)。端末では pager で表示する。
    fn page(&mut self, text: &str);

    /// 表示を受け取る側が閉じたか (`leani | head` の head が終了した)。閉じたら、
    /// 入力のループは残りの入力を実行せずに終わる。
    fn closed(&self) -> bool {
        false
    }
}

/// エンジンを用意できない。起動時なら起動を中止する。起動後なら REPL は続ける。
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct EngineError(pub String);

/// 設定が読めない、または指定された環境が無い。
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ConfigError(pub String);

/// loogle への問い合わせが失敗した (ネットワーク、HTTP のエラー、応答の形)。
/// 呼び出し側は 1 行で報告してセッションを続ける。
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct SearchError(pub String);

/// 今の namespace と open の一覧 (`queries::SCOPE_QUERY` の応答)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// open した名前空間と、`hiding` した名前。namespace の中なら、その名前空間と
    /// 親の名前空間も含む。
    pub opens: Vec<(String, Vec<String>)>,
    /// `open Nat (succ)` や `open Lean renaming Json → J` で短い名前になったもの。
    pub aliases: Vec<String>,
}

/// ファイルの先頭のヘッダ (`pure::scan_header`)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// `module` の行があるか (Lean の module system のファイルか)。
    pub module: bool,
    /// import の行。`public`、`meta`、`all` を落とさないよう、行のまま持つ。
    pub imports: Vec<String>,
}

/// Tab で何を補完するか。`pure::completion_target` がカーソルの前の文字列から決める。
///
/// `start` はカーソルの前の文字列のうち、候補で置き換える範囲の先頭 (byte)。候補まで
/// ここで決まるのは略記と `:` コマンドの名前だけで、それ以外は呼び出し側が集める
/// (名前はエンジンに問い合わせ、パスとコマンドはファイルを読み、環境の名前は設定から)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `\name` の途中。記号の候補まで決まる。
    Abbrev { start: usize, symbols: Vec<String> },
    /// `:!` のあと。`command` なら PATH にある実行できるコマンド、でなければパス。
    /// `word` は引用符とエスケープを外した語。`quote` は、語の途中で閉じていない引用符。
    Shell {
        start: usize,
        word: String,
        command: bool,
        quote: Option<char>,
    },
    /// `:` コマンドの名前。
    Meta { start: usize, prefix: String },
    /// `:l` `:load` `:save` のあとのパス。`.lean` ファイルとディレクトリだけにする。
    Path { start: usize, word: String },
    /// `:env` のあとの環境の名前。
    Env { start: usize, prefix: String },
    /// 定数の名前。
    Name { start: usize, prefix: String },
}

/// 補完の候補 1 つ。カーソルの前の文字列の `start` (byte) から後ろを `text` で置き換える。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub start: usize,
    pub text: String,
}

/// エンジンとのやりとりが失敗した理由。
///
/// 理由ごとに型を分けず 1 つの enum にして、呼び出し側が `match` で分ける。エラーを
/// 作る箇所と分ける箇所が別のモジュールなので、どちらでもないここに置く。
///
/// 値ごとに、返す箇所と、扱う箇所と、利用者に表示する文を次の表に挙げる。
/// 「`guard`」は `Repl::guard` と `guard_quiet` のことである。
///
/// | 値 | 返す箇所 | 扱う箇所と表示 |
/// |----|----------|----------------|
/// | `Setup` | `boot` のエンジンの用意 (toolchain、clone とビルド、lake env)。`Engine::new` と `Engine::restart` が呼ぶ | 起動時は `cli::start_failure` が理由をそのまま表示し、起動をやめる。`:env` は「〜で起動できなかった」と表示して元の環境に戻る。再起動では `Repl::revive` が「エンジンを再起動できなかった」と表示する |
/// | `Died` | `Engine::send` (応答を読めない、書き込みに失敗した)。`Engine::boot` は import の失敗もこの値で返す | `guard` が「エンジンが異常終了した。再起動する…」と表示し、再起動して 1 回だけ再実行する。起動時は「エンジンが起動しなかった」と理由を表示し、起動をやめる。`:env` と再起動では `Setup` と同じに扱う |
/// | `Interrupted` | `Engine::send` とエンジンの用意で Ctrl-C を押したとき | `guard` が「^C 中断した」と表示して再起動し、再実行しない。再起動の途中なら、`Repl::revive` が「^C 再起動を中断した」と表示する。起動時は終了コード 130 で終了する。`:env` は元の環境に戻る |
/// | `NoEnvironment` | 環境が無いときの `Engine::send_cmd` (環境を作り直さない送り方) と `Engine::reset` | 宣言や式の入力と `:t`、`:i`、`:p` は、送る前に `Repl::no_env` で環境が無いことを確かめ、「エンジンが使えない。:restart で再起動できる」と表示する。`Engine::query` は送らずに `None` を返す。`:reset` は「元になる環境が無い」と表示する。ほかの経路で `guard` に届くと「内部エラー」と表示する |
/// | `Io` | `Engine::spawn` (elan が無い、起動できない) と、パスだけを渡した `Engine::load_file` (ファイルを読めない) | 起動時、`:env`、再起動では `Died` と同じに扱う。再起動の中で `:l` したファイルを読み込み直せなかったときは、その理由を表示する。`send` は読み書きの失敗を `Died` に変えるので、`guard` には届かない |
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EngineFault {
    /// `EngineError` と同じ。
    #[error("{0}")]
    Setup(String),
    /// repl のプロセスが応答しなくなった。呼び出し側は repl を再起動する。
    #[error("{0}")]
    Died(String),
    /// Ctrl-C が押された。評価中なら repl とのやりとりがずれているので、呼び出し側は
    /// repl を再起動する。エンジンを用意している途中 (`boot`) なら、用意をやめる。
    #[error("^C")]
    Interrupted,
    /// 環境が無いのに、環境の上で入力を実行しようとした。呼び出し側のバグ。
    ///
    /// 環境を指定せずに送ると、repl は Init だけの環境を作って答える (型が正しくない、
    /// 宣言が消える)。エラーを出さずに進むよりは、ここで止める。
    #[error("{0}")]
    NoEnvironment(String),
    /// ファイルやプロセスの操作が失敗した。
    #[error("{0}")]
    Io(String),
}

impl From<EngineError> for EngineFault {
    fn from(e: EngineError) -> Self {
        EngineFault::Setup(e.0)
    }
}
