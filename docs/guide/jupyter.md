# Jupyter で使う

leani は Jupyter のカーネルとしても使える。
セルには、端末の leani に入力するのと同じ内容を書く。

## インストール

カーネルは Python 版の leani で動く。[uv](https://docs.astral.sh/uv/) が必要。

```
uv tool install 'leani[jupyter] @ git+https://github.com/watanany/leani'
leani-kernel install
```

登録した「Lean 4 (leani)」カーネルは、別にインストールした JupyterLab からも使える。

## 端末との違い

- カーネルは略記を Tab でだけ置き換える。JupyterLab には、space で置き換える仕組みが無い
- 最初のセルは、エンジンを起動するので時間がかかる。エンジンが起動するまでは、定数名の補完も使えない
- 証明モードでは、`:prove` のセルを実行したあと、タクティクを 1 つずつ別のセルに書く
- `:!` の出力は、コマンドが終わってからまとめて表示する。セルからは入力できないので、`vim` のような対話するコマンドは使えない

カーネルは Python 版の leani で動くので、次のところも端末の leani と違う。

- 証明モードの `:undo` は、直前のタクティクを 1 個だけ取り消す。`:undo 2` のように個数を付けても 1 個だけ取り消す
- `:time` は引数を見ずに、実行時間を表示するかを切り替える。`:time off` でも、表示していなければ表示するようになる
- `:save` は、init の宣言を `-- leani: ここから init ファイルの内容` の行で囲まずに書き出す。書き出したファイルを `:l` すると、カーネルは init の宣言を実行し直すので、init の宣言を 2 回実行する。init に名前のある宣言があると、同じ名前の宣言がエラーになり、そのセッションでは init を使わない
- 設定ファイルの `project` と `engine` の相対パスは、設定ファイルのあるディレクトリではなく、カーネルのカレントディレクトリから解決する。設定ファイルに [config.md](config.md) の表に無いキーがあっても、カーネルは起動する
- `default` の環境が無いとき、lakefile に default target の `lean_lib` があっても、カーネルは default target でない `lean_lib` (テスト用の lib など) も import する。その lib をビルドしていないと、起動に失敗する
- `module` で始まるファイルは、`:l` で読み込めない
