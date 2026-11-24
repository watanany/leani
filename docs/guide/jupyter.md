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
