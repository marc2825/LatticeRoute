# Phase 9　完全セットの公開板評価と期限付き探索

このページは開発時の測定記録です。公開版の指値板と予測市場の実験は合成データで実行でき、観測時の計測値とは異なります。 [公開版の再現手順](../audit/README.md)

## 完了条件

| 条件 | 検証結果 |
| --- | --- |
| 完全セットの提案を公開板と合成板で照合できる | 公開4条件の16ケースと合成12ケース。2手法の56試行が整数参照と一致 |
| 締切時に検証済みの候補だけを返す | 同じリビジョンと注文の候補を0 msでも保持。コールドの0 msでは候補なし。更新後の流用を回帰で拒否 |
| 公開板の再購読後に複数銘柄の状態を組み立てられる | 2銘柄で切断を注入し、別接続の完全スナップショットから復帰。時計のずれと銘柄間の時刻差を検出 |
| 両RPCを照合し、再編成を実状態で再現する | 12分間の61遷移がオフラインで一致し、先頭と末尾は2 RPCで一致。観測中の再編成は0件で、両枝の実状態での復旧計測は継続課題 |

## 完全セットの提案

`prediction-complete-set` は、同一ロット・手数料ゼロの板が結果ごとに一つあるとき、担保建ての買付・結合と分割・売却を探索する。全結果を同じ数量で執行し、いずれかの板の価格水準が切り替わる点で限界利益を更新する。買い側の合計価格は上昇し、売り側は低下するので、限界利益がゼロ以下になった点で走査を止める。板の残量、費用を前払いした後の資金、担保・持分の残高、整数の上限も数量に反映する。提案は混在市場の独立採点で再実行し、純利益が正の候補がなければ空の計画を返す。最適化の範囲はこの二つの計画の形に限る。[Rust実装](../src/prediction/complete_set.rs) · [共通形式](format.md#single-condition-prediction-markets)

```bash
target/release/latticeroute solve --solver prediction-complete-set --input instance.json > submission.json
target/release/latticeroute judge instance.json submission.json
```

Polymarketの公開板から手数料ゼロでネガティブリスクが無効の二値条件を4件選んだ。条件内の板の時刻差は各0 ms、受信時の経過時間は931〜24,299 ms。実験では経過時間30秒以下、板の時刻差1秒以下を採用条件とした。5持分を1ロットとして価格水準ごとの数量を切り下げ、公開板の表示数量を裏付ける残高をモデル化した。条件ごとの実際のオンチェーン供給量と預託担保、板間で共有される注文・資金の特定は今後の検証対象。資金25または100、固定費0または0.10を組み合わせた16ケースでは、モデル条件下の最良結果はすべて取引なしだった。[公開板データと正規化](../audit/snapshots/README.md#polymarket-binary-order-books) · [Polymarket公開板API](https://docs.polymarket.com/api-reference/market-data/get-order-books-request-body)

合成12ケースを加えた全28ケースで、同一計画の形を対象とする独立した整数ロット列挙に一致した。1ロットだけを試すベースラインとの比較では11件で純スコアが改善し、17件で同値だった。全56試行が独立採点を通過した。[実測結果](../audit/recorded/phase9-summary.json)

## 期限付き探索

`MarketSearch::solve_until` とPythonの `MarketSearch.solve_for` は、同じ見積もり上限の中で、最大128回、最大2,048回、残りの順に混在探索を進める。各段階で独立採点を完了した候補を保持し、時刻は探索中のチェックポイントと検証の前後で確認する。終了時には `time_limit`、`quote_limit`、候補あり、候補なしを区別し、`best` に計画と採点済みスコアを返す。同じ注文とリビジョンの候補があれば、期限経過後に検証をやり直さず返せる。市場更新でその候補が失効する。入力処理や実行中の整数検証を中断する強制期限は外側のプロセス制限で扱う。[期限付き探索の実装](../src/market/search.rs)

```python
run = search.solve_for(request, time_limit_ms=5, max_quotes=12_000)
candidate = run["best"]
```

```bash
target/release/latticeroute solve --solver market-search --time-limit-ms 4 --input instance.json
```

2026年12月2日、Linux x86-64、Intel Core i7-12700F、Rust 1.95.0、CPython 3.12.3で測定した。6ケースを各5回解いた。1 ms指定では1,000・10,000プールの各5試行すべてが `time_limit` で検証済み候補を返した。Pythonの呼び出し時間の中央値はそれぞれ1.04 msと1.07 ms。セッション構築は呼び出し時間の集計外。0 ms指定のコールド試行ではすべて候補なしで、事前に採点を済ませた6ケースでは全候補を保持した。[実測結果](../audit/recorded/phase9-summary.json)

| 外側のプロセス制限 | 通常探索 | 内部4 msの段階探索 |
| --- | --- | --- |
| 10 ms | 5件検証済み、1件タイムアウト | 5件検証済み、1件タイムアウト |
| 35 ms | 6件検証済み | 5件検証済み、1件候補なし |

プロセス比較では入力処理と起動も期限に入る。返された候補は独立採点に通し、検証時間とピークRSSを個別に記録した。[再現手順](../audit/README.md#complete-set-proposals-cooperative-deadlines-and-resubscription)

## 公開板の再購読と時刻整合

OKXの読み取り専用購読は、ソケットの終了・シーケンスの不連続・ハートビートの応答切れで再接続する。切断時に旧接続の板を破棄し、ETH/USDT・SOL/USDTそれぞれの新しい全板が揃ってから一時点の市場を構成する。銘柄間の時刻差と、受信時計に対する鮮度・未来時刻の許容差を独立して設定できる。今回の切断は試験としてローカルで挿入した。[レコーダー](../audit/snapshots/follow_okx.mjs) · [OKX公開WebSocket仕様](https://www.okx.com/docs-v5/en/)

取得ログでは取引所時刻が受信時刻より最大1,206 ms先で、最大の銘柄間差は301 msだった。銘柄間250 ms、経過時間1,000 ms、未来時刻の許容250 msでは199時点が採用され、切断から採用まで3,757 msだった。未来時刻の許容だけを1,500 msにすると257時点が採用され、切断から398 msで両板が揃った。この条件でも銘柄間差250 msを超えた2時点を拒否した。許容値の変更は固定ログ上の比較条件。[時刻照合の実測](../audit/recorded/phase9-summary.json)

## Ethereumと検証結果

PublicNodeを主、dRPCを予備として、公開RPCで12分間追跡した。高さ26,543,072から26,543,133までの61遷移が記録と一致し、先頭と末尾の6プールは両RPCで全状態を照合した。採取中に再編成は発生しなかった。除外枝を含む実状態での復旧時間と、取引会場をまたぐ長時間の状態整合は次の計測対象。[採取データとチェックサム](../audit/snapshots/README.md#okx-reconnection-and-ethereum-observation)

Rustは全機能196件、既定機能無効48件、CPython 3.10と3.12では各41件が成功した。整形、Clippy、依存ライセンス、Node.jsの構文検査も通過した。[ロードマップ](../ROADMAP.md)
