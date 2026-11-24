# 証明モード

エディタで Lean を書くときのように、ゴールを見ながらタクティクを 1 つずつ入力するモード。

REPL では書きかけの証明を入力できないので、埋めたい位置に `sorry` を書いて定理を入力する。
leani は `sorry` の位置のゴールを表示する。続けて `:prove` を実行すると、
その `sorry` をタクティクで 1 つずつ埋めていける。
証明が終わると、leani は `sorry` を証明に置き換えた定理を実行し直す。

## 例

```
λ> theorem tt (n : Nat) : n + 0 = n := by sorry
1:9  theorem tt (n : Nat) : n + 0 = n := by sorry
             ^^
  declaration uses `sorry`
sorry 1 [proofState 0]
  n : Nat
  ⊢ n + 0 = n
-- :prove で証明モードを始められる (sorry 1 個)
λ> :prove
証明モード: 1 回の入力が 1 タクティク。:goals ゴール  :script スクリプト  :undo 取り消す  :done 終了
goal
  n : Nat
  ⊢ n + 0 = n
⊢> induction n with
 |   | zero => rfl
 |   | succ k ih => simp
 |
証明完了。
-- スクリプト:
  induction n with
    | zero => rfl
    | succ k ih => simp
-- sorry をスクリプトで置き換えて実行する:
  theorem tt (n : Nat) : n + 0 = n := by
    induction n with
      | zero => rfl
      | succ k ih => simp
```

## sorry を書く位置

`sorry` は証明の途中に書いてもよい。表示されるゴールは、その位置までのタクティクを
実行したあとのもの。置き換えるのは `sorry` だけで、前後のタクティクはそのまま残る。

```lean
theorem foo (hp : p) (hq : q) : p ∧ q := by
  constructor
  · exact hp
  · sorry
```

`sorry` が 2 つ以上あるときは、`:prove 2` のように何番目の `sorry` かを指定する。
1 つ証明し終わったら、残りの `sorry` も `:prove <n>` で続けて証明できる。
証明の途中で `:prove` を実行すると、leani は途中の証明を捨てて、新しい証明を始める。
`:= sorry` のように項の位置に書いた `sorry` は置き換えられない (宣言は `sorry` のまま残る)。

## 入力

- 1 回の入力が 1 タクティクになる。
- `induction n with` のように続きが必要な行を入力すると、`  |  ` で続きを待つ。空行で確定する。
- ゴールが 2 つ以上あるときは、leani は `goal 1/2` のように番号を付けて全部表示する。
- leani は、エラーになったタクティクを記録しない。状態はそのままなので、別のタクティクを入力し直せる。

## コマンド

| コマンド       | 動作                                       |
| -------------- | ------------------------------------------ |
| `:goals`, `:g` | 今のゴールを表示する                       |
| `:script`      | ここまでに入力したタクティクを表示する     |
| `:undo [n]`    | 直前の n 個のタクティクを取り消す          |
| `:done`, `:q`  | 証明を途中でやめる (宣言は `sorry` のまま) |
| `:help`        | 証明モードのコマンドを表示する             |

`:t` や `:i` などのほかのコマンドも、証明モードのまま使える。
証明モードの `:q` は leani を終了しない。証明モードを終えるだけ。

証明モードの外で `:goals` を実行すると、残っている `sorry` とそれぞれのゴールを表示する。

## 提案されたタクティク

`exact?` や `simp?` を入力すると、leani は Lean が提案したタクティク (`exact Nat.add_zero n` など) をスクリプトに記録する。
leani は、完成した宣言に `exact?` ではなく、提案されたタクティクを書く。

## 注意

- `:prove` で証明できるのは、**直前に入力した宣言**の `sorry` だけ。あとから別の宣言を入力すると、`:prove` は使えなくなる。
- 証明の途中でエンジンが再起動すると、証明モードは終わる。入力したタクティクは反映されない。
