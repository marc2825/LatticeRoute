# LatticeRoute

[English](README.md) | 日本語

[![Verification](https://github.com/marc2825/LatticeRoute/actions/workflows/ci.yml/badge.svg)](https://github.com/marc2825/LatticeRoute/actions/workflows/ci.yml)

LatticeRoute は、市場スナップショット上の取引経路探索と裁定を扱う Rust ライブラリです。ソルバーは整数のスワップを順に並べた取引計画を提案します。独立した評価器がその計画をスナップショット上で再実行し、実行後の残高からスコアを決めます。入力量の超過、中間トークンの残高、最小受取量の未達、256 ビット整数の桁あふれがある計画は、スコアを付けずに棄却します。

LatticeRoute はオフライン実験のための研究用ソフトウェアです。アダプターは公開の市場データを読み取りますが、鍵の保持、トランザクションの署名、注文の送信は行いません。スコアは与えられたスナップショットと費用モデルに対する値で、実際の約定結果を示すものではありません。

詳細なドキュメントは英語で書かれています。

## 主な機能

- 定積プール、Uniswap v3 の算術に従う集中流動性プール、集約指値板、単一条件の予測市場の完全セットを整数でリプレイします。
- ガス代、固定費、事前に確保する手数料、経路数・プール数・ホップ数の上限を含む実行費用を扱います。
- 小規模問題の全探索、費用を考慮したビームサーチ、協調的な期限とウォームスタートに対応した混在市場の探索、双対分解による上界推定を備えています。
- 同梱の RouteViz にある 6 種類の経路探索と裁定スキャンを、同じ評価器で採点するベースラインとして使えます。
- Rust API、`latticeroute` CLI、Python パッケージ、任意の言語で書いた外部ソルバーが、バージョン付きの共通 JSON 形式を使います。
- ベンチマークランナーは、ケースごとの期限とピーク RSS を測り、独立に採点した結果を対にして比較します。
- リビジョンを検証するスナップショット差分、再編成の巻き戻しに対応した Ethereum ブロック追跡、シーケンスを検証する指値板フィードを提供します。
- 経路と判定を確認できるローカルのブラウザ表示があります。

各モデルは、Uniswap QuoterV2 の応答、SciPy と CVXPY、有理数による厳密計算、整数の全列挙などの独立した参照と照合しています。[検証と制約](docs/verification.md)

## クイックスタート

検証用のワークフローは Linux 上の Rust 1.95.0 と CPython 3.10・3.12 を使います。Rust ライブラリは、このリポジトリに同梱した RouteViz を依存先としてビルドできます。

```bash
cargo test --locked --workspace --all-features
cargo run --locked --example replay
cargo run --locked --features dual --example optimize
```

合成インスタンスを解いて独立に採点するには、ローカルの Python wheel と CLI をビルドします。[Python ガイド](docs/python.md#installation)

```bash
python3 -m venv .venv
.venv/bin/python -m pip install maturin==1.10.2
.venv/bin/maturin build --locked --release --compatibility linux -i .venv/bin/python
.venv/bin/python -m pip install --no-deps target/wheels/latticeroute-*.whl
cargo build --locked --release -p latticeroute-cli

demo=$(mktemp -d)
.venv/bin/latticeroute-bench generate "$demo/suite" --count 1 --objective swap_exact --seed 42
case_file="$demo/suite/instances/0000.json"
target/release/latticeroute solve --solver hybrid --input "$case_file" > "$demo/submission.json"
target/release/latticeroute judge "$case_file" "$demo/submission.json"
```

判定の状態は、符号付きスコアと整数評価を伴う `verified`、理由を伴う `rejected`、または `no_candidate` のいずれかです。

## 使い方

### Rust

`evaluate(&problem, &plan)` を呼ぶと、決済後の出力量または符号付きの裁定利益、更新後の準備金と残高、トークン別の手数料合計、利用した異なるプールの数が得られます。crate のドキュメントに完全な例があり、`cargo doc --open` で確認できます。

- `costs` は、順序付きの経路にガス代、固定費、経路の上限を適用します。`evaluate_costed` は計画を採点し、`solve_exact` はノード数の上限付きで小規模問題を列挙します。
- `market` は、定積プール、集中流動性プール、指値板を混在させた経路を、同じ実行費用とウォレットの検査でリプレイします。`MarketSearch` はスナップショット差分の前後で有効な見積もりを再利用し、同じ注文とリビジョンで最後に検証した候補を保持します。`MarketSearch::solve_until` は、協調的な期限までに検証を終えた最良の候補を返します。
- `prediction` は、スワップ、完全セットの分割と結合、確定後の償還を一つのウォレットでリプレイし、担保と発行残高を管理します。
- `protocol` は、バージョン付きのインスタンスと提出物の型、組み込みソルバー、`judge` を定義します。
- `dual` 機能を有効にすると、連続緩和の上界を数値的に推定する `dual::solve_dual` と、可能な場合に整数計画を構築して検証する `dual::solve` が使えます。大規模な費用付き市場向けの `costs::solve_hybrid` もこの機能で有効になります。`routeviz-baseline` 機能は RouteViz のベースラインを追加します。

### CLI

```bash
target/release/latticeroute solvers
target/release/latticeroute solve --solver market-search --time-limit-ms 12 --timings --input instance.json > submission.json
target/release/latticeroute judge instance.json submission.json
target/release/latticeroute bound instance.json
target/release/latticeroute market-diff before.json after.json > delta.json
target/release/latticeroute market-apply before.json delta.json > applied.json
```

`--timings` を付けると、入力、準備、探索、再実行、出力の時間を JSON で標準エラーに出力します。

### Python

```python
import latticeroute

instance = latticeroute.generate(42, tokens=12, objective="swap_exact")
submission = latticeroute.solve(instance, "hybrid")
verdict = latticeroute.judge(instance, submission)
bound = latticeroute.upper_bound(instance)
```

`latticeroute.MarketSearch` はリビジョンをまたいで市場のセッションを保持し、`solve_for` は期限付きで探索します。`latticeroute.follow.MarketTracker` は `BlockSource` から親子関係でつながったリビジョンを追跡し、保持している履歴の範囲で再編成を巻き戻し、チェックポイントを保存します。`latticeroute.depth.DepthFeed` はシーケンスでつながった板の更新を適用し、欠落があれば板を使用不可にして、完全なスナップショットで再開します。[Python ガイド](docs/python.md)

### 組み込みソルバー

CLI と Python パッケージにはすべてのソルバーが含まれます。Rust crate では、括弧内の機能を有効にしたときに使えます。

| ソルバー | 問題の種類 | 方式 |
| --- | --- | --- |
| `exact` | `costed` | 小規模問題で経路と整数の投入量を全探索する。ノード数の上限を指定できる |
| `hybrid`（`dual`） | `costed` | 双対解で候補経路を絞り、費用による枝刈りとビームサーチを行う |
| `gross-first`（`dual`） | `costed` | 比較用に、費用を無視して候補を作る `hybrid` |
| `dual`（`dual`） | `standard` | 双対分解から整数計画を作る |
| `routeviz-dijkstra`、`routeviz-bellman-ford`、`routeviz-amount-aware`、`routeviz-split-dp`、`routeviz-split-fw`、`routeviz-prime`（`routeviz-baseline`） | `standard` スワップ | RouteViz の経路探索ベースライン |
| `routeviz-arbitrage-scan`（`routeviz-baseline`） | `standard` 裁定 | RouteViz の裁定スキャン |
| `market-direct` | `market` | 単一プールで最良のものを選ぶ |
| `market-search` | `market` | 混在プールで分割経路と資金付き裁定を探索する。期限を指定できる |
| `market-adaptive` | `market` | 注文と市場に応じて、直接探索、定積市場での `hybrid`、混在探索を使い分ける |
| `prediction-complete-set` | `prediction` | 同一ロットで手数料のない板に対し、買付と結合、または分割と売却を探索する |

### 外部ソルバーとベンチマーク

外部ソルバーは標準入力からインスタンスを一つ読み、標準出力に提出物を一つ書きます。提出物にはプロトコルのバージョンと提案する計画だけを含め、スコアは含めません。[プロトコル](docs/format.md#protocol-v1) · [ソルバーの例](examples/solvers/direct.py)

`latticeroute-bench` は、スイートを生成し、組み込みソルバーと外部ソルバーをケースごとの期限付きで実行し、独立に採点したスコアを対にして比較します。[ベンチマークガイド](docs/benchmarks.md)

### 可視化

`web/dist/index.html` をブラウザで開くと、同梱の例を表示できます。インスタンス、提出物、判定のファイルを読み込むこともできます。ファイルはブラウザ内だけで処理します。

## ドキュメント

| ドキュメント | 内容 |
| --- | --- |
| [問題と取引計画の形式](docs/format.md) | 市場、目的、計画、費用、プロトコル、スナップショット、予測市場の形式 |
| [Python パッケージ](docs/python.md) | インストール、求解と採点、市場セッション、ブロック追跡、板フィード |
| [ベンチマークと外部ソルバー](docs/benchmarks.md) | スイート、独立評価用シード、ソルバープロセス、結果ファイル |
| [検証と制約](docs/verification.md) | 独立した参照、フェーズ別の記録、制約、今後の課題 |
| [監査とベンチマークの再現](audit/README.md) | 公開版の回帰テスト、実験、読み取り専用の取得を行うコマンド |
| [市場データ](audit/snapshots/README.md) | 同梱データの取得元、ブロックハッシュ、チェックサム |
| [ソースとライセンスの記録](PROVENANCE.md) | 上流のリビジョン、ライセンス、データの出典、論文 |
| [公開範囲](docs/publication.md) | 公開スナップショットに含まれるものと確認の手順 |
| [貢献方法](CONTRIBUTING.md) · [セキュリティポリシー](SECURITY.md) | 開発時の検査、不具合の報告、脆弱性の報告 |

## リポジトリの構成

| パス | 内容 |
| --- | --- |
| `src/` | `latticeroute` ライブラリ |
| `crates/latticeroute-cli/` | `latticeroute` コマンド |
| `bindings/python/`、`python/latticeroute/` | Python 拡張モジュール、パッケージ、ベンチマークランナー |
| `tests/`、`python/tests/` | Rust と Python の回帰テスト |
| `examples/` | Rust の例と、標準ライブラリだけで書いた Python ソルバー |
| `audit/` | 実験スクリプト、読み取り専用のデータアダプター、固定データ、記録サマリー |
| `vendor/routeviz/` | ピン留めした上流リビジョンの RouteViz ソース |
| `web/dist/` | ローカルの可視化 |

## ライセンス

LatticeRoute は MIT ライセンスで公開しています。同梱の RouteViz ソースは独自の MIT ライセンスを保持しています。[LICENSE](LICENSE)、[NOTICE](NOTICE)、[PROVENANCE.md](PROVENANCE.md) を参照してください。
