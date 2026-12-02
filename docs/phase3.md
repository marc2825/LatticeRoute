# Phase 3 Python APIと実験環境

このページは開発時の検証記録です。公開版の回帰テストと再現手順は監査ガイドを参照してください。 [公開版の再現手順](../audit/README.md)

## 完了条件

| 条件 | 検証方法 |
| --- | --- |
| Rust・Python・CLIが同じ入出力と独立採点器を使う | 同じ費用付き問題をRust CLIとインストール済みwheelで求解し、候補・判定・整数上界を照合 |
| 外部ソルバーを共通制約で比較できる | 標準ライブラリだけを使うサンプルを組み込みソルバーと同じ入力、プロセス単位の期限、並列数で実行 |
| 無効解でスコアが出ない | 入力量超過、スコアの自己申告、候補なし、異常終了、時間超過、出力サイズ超過、実行可能な負スコアを回帰テスト |
| 実験を再現して比較できる | 開発用と独立評価用のシードからスイートを再生成し、入力のSHA-256と採点結果を保存。同一ケースの比較と不一致の拒否を検証 |

## インストールとAPI

リポジトリのルートでローカルwheelとRust CLIをビルドする。Pythonパッケージの下限はCPython 3.10。並列ベンチマークのプロセス計測はLinuxのGNU time（`/usr/bin/time`）を使用する。

```bash
python3 -m venv .venv
.venv/bin/python -m pip install maturin==1.10.2
.venv/bin/maturin build --locked --release --compatibility linux -i .venv/bin/python
.venv/bin/python -m pip install --no-deps target/wheels/latticeroute-*.whl
cargo build --locked --release -p latticeroute-cli
```

```python
import latticeroute

instance = latticeroute.generate(42, tokens=12, objective="swap_exact")
submission = latticeroute.solve(instance, "hybrid")
verdict = latticeroute.judge(instance, submission)
bound = latticeroute.upper_bound(instance)
```

Rustは `latticeroute::protocol::{Instance, Submission, Solver, BuiltinSolver, judge, upper_bound}` を公開する。新しいRustソルバーは `Solver` を実装し、実行順序付きの `Submission` を返す。外部言語のソルバーはstdinで問題を受け取り、stdoutへ候補をJSONで1件出力する。出力に充てるフィールドはプロトコルバージョンと候補だけ。stderrは診断の記録に使う。[共通形式](format.md#protocol-v1) · [外部ソルバーの全コード](../examples/solvers/direct.py)

| 組み込みソルバー | 対象 |
| --- | --- |
| `dual` | `standard` スワップ・裁定 |
| `routeviz-dijkstra`、`routeviz-bellman-ford`、`routeviz-amount-aware`、`routeviz-split-dp`、`routeviz-split-fw`、`routeviz-prime` | `standard` スワップ |
| `routeviz-arbitrage-scan` | `standard` 裁定 |
| `hybrid`、`gross-first`、`exact` | `costed` スワップ・裁定。`exact` は小規模向けで、ノード上限を指定可能 |

`gross-first` は候補生成時に費用をゼロにし、評価時に指定費用を適用する。`routeviz-*` は共通市場形式からRouteVizのグラフを組み立てる。元のトークン価格やハブ情報を含む比較はPhase 0の監査を参照。[Phase 0検証](phase0.md)

```bash
mkdir -p benchmarks/results
.venv/bin/latticeroute-bench generate benchmarks/results/dev --count 24 --tokens 12 --seed 42
target/release/latticeroute solve --solver hybrid \
  --input benchmarks/results/dev/instances/0000.json > benchmarks/results/candidate.json
target/release/latticeroute judge benchmarks/results/dev/instances/0000.json benchmarks/results/candidate.json
target/release/latticeroute bound benchmarks/results/dev/instances/0000.json
```

## 並列実験の再現

`generate` の既定値は費用付きの混合スイートで、厳密入力、上限入力、裁定を順に生成する。`--standard` で費用なし、`--objective swap_exact` などで目的を固定できる。作成済みのインスタンスを `pack SUITE INSTANCE ...` に渡すと、過去市場や独自市場も同じ手順で評価できる。各コマンドは新規の出力ディレクトリを作成する。

```bash
direct_cmd=$(.venv/bin/python - "$PWD/examples/solvers/direct.py" <<'PY'
import json
import sys
print(json.dumps([sys.executable, sys.argv[1]]))
PY
)
.venv/bin/latticeroute-bench run benchmarks/results/dev benchmarks/results/dev-run \
  --solver hybrid '["target/release/latticeroute","solve","--solver","hybrid"]' \
  --solver gross-first '["target/release/latticeroute","solve","--solver","gross-first"]' \
  --solver direct "$direct_cmd" --time-ms 2000 --jobs 4
.venv/bin/latticeroute-bench compare benchmarks/results/dev-run hybrid benchmarks/results/dev-run gross-first
```

各ソルバーはケースごとに新しい作業ディレクトリで動く。実行ファイル以外のファイル引数は絶対パスを使用する。ジョブ内で起動したプロセスグループを期限に達した時点で終了する。stdout上限は8 MiBで、stderrの先頭16 KiBを保存する。ソルバーは実行ユーザーと同じ権限で起動するため、実行コマンドと独立評価用の資産は評価者が管理する。

`run.json` はスイート、コマンド、制限、環境、`results.jsonl` のSHA-256を記録する。各結果には判定、ソルバーの壁時計時間、独立採点時間、ピークRSSを保存する。ソルバーの時間には計測コマンドの起動と計画構築を含む。双対求解、計画構築、再実行の内訳は従来のRust APIと監査で確認できる。ピークRSSはGNU timeで各コマンドを計測した値で、期限で打ち切られた計測値は欠損として扱う。並列数とマシンが時間比較に影響する。[Phase 1の内訳](phase1.md) · [Phase 2の内訳](phase2.md)

採点済みの行には、総出力または裁定利益、実行費用、利用プール・経路数、プール手数料、符号付き純スコア、整数上界との差を保存する。純スコアと差は決済トークンの最小単位で、10進文字列として保存する。上界は準備金と最低費用から得た保守的な整数上界で、正確な最適値は小規模の厳密探索を完了した場合に得られる。`compare` は入力ハッシュが一致するケースで双方の実行可能解を比較し、片方または双方の解がないケースも件数に残す。

## 独立評価用シード

開発用は64ビット整数の下半分から固定シードで生成する。独立評価用は上半分から無作為に選び、権限0600のファイルを新規作成する。スイートの記録にシード列のSHA-256を残す。ソルバーへ渡すstdinには同じ問題JSONだけが入り、シードやケースIDは含まれない。同一実験の再現に使うシードファイルとスイートは評価担当者が保持する。

```bash
.venv/bin/latticeroute-bench seeds /path/to/evaluation-seeds.json --count 24
.venv/bin/latticeroute-bench generate benchmarks/results/evaluation \
  --count 24 --tokens 12 --seed-file /path/to/evaluation-seeds.json
```

## 検証結果

2026年12月2日にLinux x86-64、Intel Core i7-12700F、Rust 1.95.0、CPython 3.12.3で計測した。4並列で各試行の期限は2秒。74ケース、234試行のうち204件を採点し、取引条件に違反した12件とベースラインの実行エラー18件はスコアを付けずに記録した。[測定結果と入力の記録](../audit/recorded/phase3-summary.json)

| 費用付きスイート | ケース数 | `hybrid`の採点件数 | `hybrid`対`gross-first`（勝／同／負） | `hybrid`のみ有効 |
| --- | ---: | ---: | ---: | ---: |
| 開発用シード42 | 24 | 24 | 17／0／1 | 6 |
| 独立評価用シード | 24 | 24 | 16／1／1 | 6 |
| Ethereum過去市場 | 14 | 14 | 1／13／0 | 0 |

独立評価用の中央値は `hybrid` でソルバー5.045 ms、独立採点0.115 ms、ピークRSS 3,520 KiB。外部Pythonソルバーはそれぞれ14.707 ms、0.089 ms、10,880 KiBだった。費用付き3スイートの62件すべてで外部ソルバーの計画が採点され、裁定では取引なしを提出した。

費用なしの厳密入力スワップ12件は `generate --standard --objective swap_exact --count 12 --tokens 12 --seed 123456` で再現できる。`dual`と外部ソルバーは全件採点された。`routeviz-split-fw` は入力量の超過7件と不足2件、`routeviz-prime` はプール別入力が不足した9件で実行可能な計画を組み立てられず、各3件が採点された。元の回帰テストと入力形式を保った上で、共通CLIにも同じ検査が適用される。[上流結果の再実行](phase0.md)

Ethereumの14件はPhase 2の生成処理を呼び出して、ブロック19,000,100と19,000,400の固定スナップショットから再現できる。`pack` 後は費用付き開発スイートと同じ `run` と `compare` を使用する。[スナップショットの取得記録](../audit/snapshots/README.md)

```bash
PYTHONPATH=audit .venv/bin/python - <<'PY'
import json
from pathlib import Path
from cost_experiment import historical_cases

root = Path("benchmarks/results/historical-inputs")
root.mkdir()
for index, case in enumerate(historical_cases()):
    instance = {"version": 1, "problem": {"kind": "costed", "data": case["problem"]}}
    path = root / f"{index:02d}-{case['variant']}-{case['name']}.json"
    path.write_text(json.dumps(instance, sort_keys=True, separators=(",", ":")) + "\n")
PY
.venv/bin/latticeroute-bench pack benchmarks/results/historical benchmarks/results/historical-inputs/*.json
```

Rustはリリース構成の169テストと、既定機能を無効にした21テストが成功した。CPython 3.10.22と3.12.3に同じwheelをインストールし、CLI照合を含む7テストが各環境で成功した。整形、Clippy、依存ライセンス検査も通過した。

短時間の探索は起動時間の影響を受けるため、アルゴリズム内部の時間はRust APIの内訳を参照する。独立採点のプロセス計測はLinuxを対象とする。読み取り専用の市場取得、集中流動性、スナップショットの差分更新はPhase 4に記録する。[ロードマップ](../ROADMAP.md)
