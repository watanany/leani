# 設定

設定ファイルは `~/.config/leani/config.toml` に置く。
無くても leani は動く。

## 環境

Lake プロジェクトと import の組み合わせに名前を付けて、**環境** として登録できる。

```toml
default = "main"

[env.main]
project = "~/src/my-project"
imports = ["MyProject"]

[env.math]
project = "~/src/my-project"
imports = ["Mathlib"]
prompt = "λ∀> "
```

| キー                 | 説明                                                                |
| -------------------- | ------------------------------------------------------------------- |
| `default`            | オプションを付けずに起動したときの環境の名前                        |
| `engine`             | 自分でビルドしたエンジン (leanprover-community/repl) のディレクトリ |
| `env.<名前>.project` | Lake プロジェクトのディレクトリ                                     |
| `env.<名前>.imports` | import するモジュールの配列                                         |
| `env.<名前>.prompt`  | プロンプトの文字列                                                  |
| `env.<名前>.engine`  | その環境だけで使うエンジンのディレクトリ                            |

この表に無いキーを書くと、leani は起動せずに、そのキーの名前を表示する。
`project` と `engine` に相対パスを書くと、leani は設定ファイルのあるディレクトリから解決する。

エンジンを自分で指定すると、`env.<名前>.engine`、`engine`、環境変数 `LEANI_ENGINE` の順に優先される。
指定しなければ、leani が起動するときに自動でビルドする。
`leani --setup` を実行すると、leani はエンジンが無ければビルドして、REPL を起動せずに終了する。

## 起動する環境の決まり方

`leani -e math` のように名前を指定すると、その環境で起動する。
`-e` を付けずに `-p` や `-i` を付けると、設定の環境を使わずに、指定したプロジェクトと import で起動する。
`-p` と `project` には、lakefile のあるディレクトリを指定する。lakefile が無ければ、leani は起動しない。
`-p ""` を付けると、Lake プロジェクトを使わずに起動する。
何も付けなければ `default` の環境で起動する。
`default` が無ければ、leani はカレントディレクトリを含む Lake プロジェクトで起動し、lakefile の default target の `lean_lib` を import する。
default target の `lean_lib` が無ければ、すべての `lean_lib` を import する。
Lake プロジェクトの外では、Lean 本体だけで起動する。
REPL の中では `:env <名前>` で環境を切り替えられる。

## init ファイル

`~/.config/leani/init.lean` に書いた宣言は、起動のたびに実行される。
leani は、`:reset` と `:l` のあとにも init の宣言を実行し直す。
実行し直して失敗したら、そのセッションでは init を使わない。

`:save` は、init の宣言も `-- leani: ここから init ファイルの内容` と `-- leani: ここまで init ファイルの内容` の行で囲んで書き出す。
書き出したファイルは `lean` でそのまま実行できる。
leani は、この行のあるファイルを `:l` したときは、init の宣言を実行し直さない。
leani はファイルの中の init の宣言を使うので、init ファイルをあとで変えても、そのファイルを `:l` したときは変える前の宣言を使う。

## module のファイル

`module` で始まるファイルも `:l` で読み込める。
その中の宣言は private が既定なので、leani は `public` を付けていない名前を Tab の候補に出さない。
名前を入力すれば評価はできる。

## 環境変数

| 環境変数         | 説明                                                                                  |
| ---------------- | ------------------------------------------------------------------------------------- |
| `LEANI_CONFIG`   | 設定ファイルのパス                                                                    |
| `LEANI_INIT`     | init ファイルのパス。空にすると init を使わない。指定したファイルが無いときは知らせる |
| `LEANI_HISTORY`  | 履歴ファイルのパス                                                                    |
| `LEANI_ENGINE`   | 自分でビルドしたエンジンのディレクトリ                                                |
| `LEANI_NO_SETUP` | 空でない値にすると、エンジンを自動でビルドしない                                      |
| `LEANI_LOOGLE`   | `:loogle` が問い合わせる URL                                                          |
| `MANPAGER`       | `:abbrev` の一覧を表示する pager。無ければ `PAGER` を使う                             |
| `PAGER`          | `MANPAGER` が無いときの pager。どちらも無ければ `less` を使う                         |
| `FORCE_COLOR`    | 空でない値にすると、端末でなくても色を付ける。`0` でも付ける                          |
| `NO_COLOR`       | 空でない値にすると、端末でも色を付けない。`FORCE_COLOR` が優先                        |

`MANPAGER`、`PAGER`、`XDG_CONFIG_HOME`、`XDG_STATE_HOME` は、空なら設定していないものとして扱う。

## ファイルの場所

| ファイル                | 場所                                       |
| ----------------------- | ------------------------------------------ |
| 設定                    | `~/.config/leani/config.toml`              |
| init                    | `~/.config/leani/init.lean`                |
| 履歴                    | `~/.local/state/leani/history`             |
| エンジン                | `~/.local/state/leani/engine/<バージョン>` |
| `lake env` のキャッシュ | `~/.local/state/leani/lake-env/`           |

`XDG_CONFIG_HOME` と `XDG_STATE_HOME` を設定していれば、leani は `~/.config` と `~/.local/state` の代わりにそのディレクトリを使う。
`lake env` のキャッシュ以外の場所は、`leani -V` で確認できる。
