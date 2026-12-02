# Phase 4 過去市場と集中流動性

このページは開発時の検証記録です。公開版の回帰テストと再現手順は監査ガイドを参照してください。 [公開版の再現手順](../audit/README.md)

## 完了条件と結果

| 条件 | 結果 |
| --- | --- |
| 固定ブロックの取得からオフライン再現まで通す | Ethereumの2ブロックでV2・V3の計4ファイルを読み取り専用で再取得し、保存版とバイト単位で照合 |
| 集中流動性の整数出力を独立参照と照合 | Uniswap V3の2プール・2方向・4入力量を2ブロックで確認。32件すべてでQuoterV2の出力量と実行後平方根価格に一致 |
| 差分更新を完全なスナップショットと照合 | 6プール・2ティックの差分を適用し、後続ブロックの状態と完全一致。古い基点や不整合なティック更新を拒否 |
| 合成市場と実市場で比較 | 同じ16注文を過去市場と均一流動性の対照市場に適用し、32件の純出力と実行可能性、時間、ピークRSSを記録 |

## 設計と利用方法

`audit/snapshots` がEthereumのアドレス、ABI、RPCを扱う。取得はHTTPSのアーカイブRPCに対する `eth_chainId`、`eth_getBlockByNumber`、`eth_call` に限定し、各プール状態と参照クォートに同じブロックハッシュを指定する。変換時にV2とV3のヘッダー、トークン順、TickLensとビットマップの一致を検査する。Rustの計算コアには、ローカルなトークン・プールIDと整数状態を渡す。[取得とデータの由来](../audit/snapshots/README.md) · [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898)

集中流動性プールはQ64.96の平方根価格、現在ティック、有効流動性、実トークン残高を持つ。整数リプレイはティックと圧縮ワードの境界ごとに手数料と丸めを計算する。ティックをまたぐたびに有効流動性を更新し、全入力を消費できる領域まで計算する。必要なティック範囲がスナップショットの外に出る場合や出力残高が不足する場合は、その計画を棄却する。定積・集中流動性の混在経路でも、経路順序、資金保存、残高、費用の事前確保を同じ規則で検証する。[共通形式](format.md#mixed-markets-and-snapshots) · [Uniswap v3 Core論文](https://blog.uniswap.org/whitepaper-v3.pdf)

`MarketSnapshot::diff` と `apply` は同じトークン・プールIDを持つ状態を更新する。差分には定積プールの準備金、集中流動性プールの価格・流動性・残高と、必要に応じたティック単位の編集が入る。取得範囲が変化したときはウィンドウを差し替える。適用前に基点リビジョンと変更対象を検証し、全変更をまとめて確定する。PythonとCLIからも同じ差分を計算・適用できる。[市場状態の実装](../src/market/snapshot.rs)

ローカルwheelをインストールしてから既存の監査手順と同様に実行する。出力先にある `before.json`、`after.json`、`delta.json`、`references.json`、`summary.json` と、ケースごとの `native.jsonl` および `run/results.jsonl` を確認できる。[wheelのビルド手順](phase3.md#インストールとapi)

```bash
AUDIT_PYTHON="$PWD/.venv/bin/python" audit/reproduce_market.sh
```

```bash
target/release/latticeroute market-diff before.json after.json > delta.json
target/release/latticeroute market-apply before.json delta.json > applied.json
target/release/latticeroute solve --solver market-direct --input instance.json > candidate.json
target/release/latticeroute judge instance.json candidate.json
```

ボット側はPythonで `market_diff(before, after)`、`market_apply(before, delta)` を呼び出せる。返されたスナップショットの `market` を共通形式 `market` の問題に渡すと、従来と同じ `solve`、`judge`、`upper_bound` が使える。外部ソルバーも `costed` 形式で候補経路を提出できる。[外部ソルバー例](../examples/solvers/direct.py)

## 実測

2026年12月2日にLinux x86-64、Intel Core i7-12700F、Rust 1.95.0、CPython 3.12.3で計測した。過去市場と対照市場は、初期価格・有効流動性・保有残高・手数料、対象注文、4つの定積プールをそろえた。対照市場は集中流動性プールのキャプチャ範囲で有効流動性を一定とした。費用は各ブロックのベースフィーに2 gweiを加え、Phase 2と同じガスモデルを使った。`market-direct` は各直接プールで同じ入力量を試し、最も純出力が大きい単一プールの計画を返す。[測定サマリー](../audit/recorded/phase4-summary.json)

| ケース群 | Rust内部の探索・構築中央値 | Rust内部の独立検証中央値 | ソルバープロセスのピークRSS中央値 |
| --- | ---: | ---: | ---: |
| 過去市場 16件 | 16.31 µs | 14.09 µs | 4,160 KiB |
| 均一流動性 16件 | 3.84 µs | 2.15 µs | 3,680 KiB |

Rust内部の時間はケースごとに128反復して中央値を取り、ケース群で集計した。プロセス計測は各ケースを1プロセスで実行し、期限を2秒に設定した。ソルバーのプロセス壁時計中央値は過去市場1.872 ms、対照市場1.307 msだった。出力量は過去市場の方が多い4件、同じ9件、対照市場の方が多い3件で、最大差は過去市場の出力量の5.6845 bpsだった。16組で選択プールは一致した。参照クォート32件では実際にまたいだ初期化済みティックは最大11個だった。

19,000,100から19,000,400への差分は6プールの状態と2ティックの更新を含む。後続の完全な状態JSONが62,239バイト、差分は1,186バイトだった。差分から再構築した後続状態でもQuoterV2の照合とベンチマークを実行した。

## 検証範囲と残存課題

Rustワークスペース176テスト、オプション機能を無効にした28テスト、CPython 3.10と3.12の各11テストが成功した。回帰には、ゼロ流動性区間、境界上での逆方向スワップ、取得範囲外の拒否、複数経路で使うプール状態の更新、混在裁定の費用と資金保存を含む。

集中流動性のサポート範囲は整数の厳密入力スワップと、保存されたティック範囲での順次リプレイ。`market-direct` の探索範囲は単一プールで、混在市場の複数経路配分と裁定候補の探索を後続課題とする。連続的な市場取得と再編成からの復旧もロードマップに記録した。[ロードマップ](../ROADMAP.md)
