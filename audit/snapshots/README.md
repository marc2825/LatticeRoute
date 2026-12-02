# Market fixtures

The exchange replay fixtures are generated from invented prices, sizes, IDs, and timestamps. The Ethereum records describe public chain state and retain their sources and checksums. The verification summary distinguishes development measurements from public fixture runs. [Verification summary](../../docs/verification.md)

## V2 reserves

These files contain end-of-block reserves for Uniswap V2 and SushiSwap V2 WETH/USDC and WETH/DAI pools on Ethereum mainnet. Each snapshot records token order, addresses, the raw `getReserves` response and the base fee per gas. The 30 bps pool fee follows the contracts' constant-product fee rule. [Uniswap V2 pair](https://github.com/Uniswap/v2-core/blob/master/contracts/UniswapV2Pair.sol) · [SushiSwap V2 pair](https://github.com/sushiswap/v2-core/blob/master/contracts/UniswapV2Pair.sol)

| Block | UTC | Block hash |
| --- | --- | --- |
| 19,000,100 | 2024-01-13 19:37:23 | `0xc541cfa2072f3d254c010e01a4c1afe887ee65f12bd9a79cb281a283c6baef64` |
| 19,000,400 | 2024-01-13 20:37:35 | `0x33c9dbb00f7eacfb468fa375faaaa90caf3629702b0ad0274564534dfc809fea` |

The capture uses `eth_chainId`, `eth_getBlockByNumber`, and historical `eth_call` for `token0`, `token1` and `getReserves`. The Phase 4 capture uses each block hash with `requireCanonical` and reproduced the saved V2 files byte for byte. The Uniswap V2 WETH/USDC reserve pair and block hash at 19,000,100 were also checked against Blockscout. The last `Sync` was in transaction `0x10138643fadaac4cfa9ca2ad6f4c5bfcfedbe6c42089bb4d6a33b3980ef105fd` at block 19,000,092. [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898) · [dRPC archive calls](https://drpc.org/docs/ethereum-api/executingtransactions/eth_call) · [Blockscout Sync transaction](https://eth.blockscout.com/tx/0x10138643fadaac4cfa9ca2ad6f4c5bfcfedbe6c42089bb4d6a33b3980ef105fd)

```bash
for block in 19000100 19000400; do
    python3 audit/snapshots/capture_eth_v2.py "$block" > "/tmp/ethereum-v2-$block.json"
    cmp "/tmp/ethereum-v2-$block.json" "audit/snapshots/ethereum-v2-$block.json"
done
```

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-v2-19000100.json` | `fa0cdc64537ff18ec8732c96154da3470ff3f9d308b67fbf6dca8f7631b6b911` |
| `ethereum-v2-19000400.json` | `8f88edeb593d460eb941ac89a8269af88318f115171395732c1f27d6d5ef32ee` |

The benchmark runs offline with these files. Its gas price is the saved base fee plus a 2 gwei scenario tip. It converts gas to USDC using the snapshot's Uniswap V2 USDC/WETH reserve ratio. Gas units are scenario inputs for the modeled routes. Reserve states, block hashes and base fees come from the chain snapshot.

## V3 concentrated liquidity

The V3 files use the same block hashes. They cover USDC/WETH at 500 ppm (`0x88e6a0c2ddd26feeb64f039a2c41296fcb3f5640`) and 3,000 ppm (`0x8ad599c3a0ff1de082011efddc58f1908eb6e6d8`). Each file retains raw ABI responses for token order, fee, tick spacing, `slot0`, active `liquidity`, and both `balanceOf(pool)` calls. The snapshot covers three contiguous compressed words per pool around the current tick. The decoder requires every tick returned by TickLens to match the set bits in the pool's `tickBitmap`. [Mainnet deployments](https://developers.uniswap.org/docs/protocols/v3/deployments/v3-ethereum-deployments) · [TickLens interface](https://github.com/Uniswap/v3-periphery/blob/main/contracts/interfaces/ITickLens.sol)

The recorded QuoterV2 responses came from `eth_call` at the same block hash as the state reads. The parameters use the saved input asset and amount, the pool fee tier and the default encoded price limit. Each pool contributes four exact inputs in each direction per block. The offline reference check compares the whole integer output and post-swap square-root price. The fixtures also preserve QuoterV2's tick-count and gas fields. [QuoterV2 interface](https://github.com/Uniswap/v3-periphery/blob/main/contracts/interfaces/IQuoterV2.sol)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-v3-19000100.json` | `9d76ee9a841eeb7bab774126dab0216ca34a4a5f0989d3f98a0100713610da84` |
| `ethereum-v3-19000400.json` | `330e2821efc88d3048bb753de62d192410d886b3153e3e991cf63960ad8b7354` |

```bash
for block in 19000100 19000400; do
    python3 audit/snapshots/capture_eth_v3.py "$block" > "/tmp/ethereum-v3-$block.json"
    cmp "/tmp/ethereum-v3-$block.json" "audit/snapshots/ethereum-v3-$block.json"
    python3 audit/snapshots/eth_market.py \
        "audit/snapshots/ethereum-v2-$block.json" "audit/snapshots/ethereum-v3-$block.json" \
        > "/tmp/market-$block.json"
done
```

Both capture scripts accept `--rpc` for an HTTPS archive endpoint that supports block-hash parameters. The offline decoder checks block and token identity and merges pools in address order within each model. [Verification summary](../../docs/verification.md)

## Ethereum block stream

The stream covers blocks 19,000,101–19,000,104 and 19,000,401–19,000,404. It starts from the existing V2 and V3 checkpoints above. `follow_experiment.py --capture` used the dRPC Ethereum archive endpoint on December 2, 2026. The saved results include the parent hash, a normalized sparse delta, RPC counts, and the SHA-256 of the canonical market snapshot independently reread at each block. The log filter pins the block hash and limits addresses to the six pools. Custody calls for both concentrated pools run even when the pool has no event. [EIP-234](https://eips.ethereum.org/EIPS/eip-234) · [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898) · [Capture and replay](../follow_experiment.py)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-stream-20240113.json` | `f22aed40983b1be333256379714ce460c7f589e12c9b916f58a82419f32a6a60` |

## Kraken ETH/USD order book

The public test builds two synthetic 20-level responses in the Kraken ETH/USD depth format. It checks fills using rational arithmetic and verifies the independent integer evaluator through a depth replacement and rollback. The original exchange observations are documented in the Phase 6 report. [Fixture generator](synthetic_books.py) · [Kraken depth format](https://docs.kraken.com/api/docs/rest-api/get-order-book/)

## Observed Ethereum fork

On 2026-06-07 at 09:29:26 JST, the Forky frame recorded a fork near beacon slots 14,497,344 and 14,497,345. The fixture keeps the source metadata and three selected fork-choice nodes, with their beacon roots and execution hashes. An independent Ethereum archive query confirmed that execution blocks 25,261,941 and 25,261,942 were canonical and linked by their parent hash. The capture includes all six monitored pool states at those two blocks. dRPC, PublicNode, and Flashbots returned no execution header for the discarded hash. The recovery test models the missing orphan market by changing one reserve from the common ancestor and then checks all six pools against the captured canonical state. [Forky frame API](https://forky.mainnet.ethpandaops.io/api/v1/frames/0ac1047c-f394-4c12-bcf3-dd1077bfff78) · [ethPandaOps Xatu dataset](https://ethpandaops.io/data/xatu/) · [Capture and replay](../reorg_experiment.py)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-fork-25261942.json.gz` | `90ab077a44871e8b6f14ba247b7f4e7baea57dedc222c31f01494d09c94a79a6` |

## OKX sequenced order books

The synthetic streams reproduce two independent snapshots, sequence-linked updates, a missed update, and recovery at a shared sequence. Both books use the ETH/USDT and SOL/USDT adapter denominations. [Fixture generator](synthetic_books.py) · [Integer conversion](okx_depth.py) · [OKX public feed format](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-order-book-channel)

## Ethereum live recording

The follower observed Ethereum mainnet for seven minutes starting around 22:34 JST on December 2, 2026. The source was dRPC with a five-second polling interval, one block per batch, and full-state verification on multiples of six. The fixture contains the initial snapshot at height 26,542,765, the next 36 checked deltas for the same six pools, and full-state digests. The head reached 26,542,801. No reorganizations were observed. dRPC and PublicNode independently returned the same full states at the first and last heights. [Block-pinned calls](https://eips.ethereum.org/EIPS/eip-1898) · [Block-pinned logs](https://eips.ethereum.org/EIPS/eip-234) · [Replay and RPC checks](../live_replay.py)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-live-20261202.json.gz` | `bd9414d240d12802b29ed4bc3e122320684e13ad4bb4cd4443ff41aec20cde55` |

## Polymarket binary order books

Four synthetic binary conditions exercise common-lot conversion, price and size precision, snapshot timestamp limits, and complete-set optimization. Market and token identities, price levels, and available size are generated locally. [Fixture generator](synthetic_books.py) · [Integer conversion](prediction_books.py) · [Batch books format](https://docs.polymarket.com/api-reference/market-data/get-order-books-request-body)

## OKX reconnection and Ethereum observation

The public OKX reconnection example creates two connection generations with a test disconnect and different exchange and receive timestamps. It checks that fresh snapshots of both instruments must arrive before the combined market can resume. [Fixture generator](synthetic_books.py) · [Alignment replay](follow_okx.py)

The second Ethereum live archive covers heights 26,543,072–26,543,133 in a 12-minute window on December 2, 2026 JST. The 61 archived changes were verified through a full state comparison at the first and last heights. [Replay and RPC verification](../live_replay.py)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-live-phase9-20261202.json.gz` | `d8c8922cba5b2b48ca46c36f7f2d8627b88fa3334c59ce799f04b5a4354d398d` |

## Phase 10 Ethereum recording

The 14-minute observation on December 3, 2026 JST starts at height 26,543,278 and ends at 26,543,349. It uses PublicNode with dRPC available as backup, a six-second polling interval, one block per batch, and full-state verification on multiples of 12. The archive contains the initial state, 71 forward transitions for the same six pools, and the resulting state digests. No reorganization was observed. The separate header sampling and order-book reconnection measurements are in the experiment summary. [Replay tool](../live_replay.py) · [Recorded summary](../recorded/phase10-summary.json)

| Fixture | SHA-256 |
| --- | --- |
| `ethereum-live-phase10-20261203.json.gz` | `4221031fc6d5abe4e0268dd1cccfe1c8d016ea2a96d64ea45947228882adfc28` |
