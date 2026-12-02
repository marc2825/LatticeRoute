# Problem and trade plan format

A problem contains the market snapshot and one objective. Token IDs are local integers from zero to `token_count - 1`. Pool IDs are the indices of the supplied pools. Keep those IDs stable when transmitting a plan alongside its snapshot. Amounts are unsigned 256-bit integers in token base units. JSON output uses hexadecimal strings, and inputs can also use decimal strings.

```json
{
  "market": {
    "token_count": 2,
    "pools": [{"tokens": [0, 1], "reserves": ["1000", "1000"], "fee_bps": 30}]
  },
  "objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"exact": "100"}}
}
```

```json
{
  "swaps": [{"pool": 0, "token_in": 0, "amount_in": "100", "min_amount_out": "90"}]
}
```

`{"at_most": "100"}` funds the same starting balance and accepts any net input debit from 0 through 100. `exact` requires the entire funded amount to be consumed by settlement. The limit measures the change in the funded balance. Any swap that tries to spend funds before they are available fails immediately. The swap objective is settled in the specified output token and requires zero remaining balance in intermediate tokens.

`{"kind": "arbitrage", "token": 0, "capital": "100"}` funds token 0, requires all other ending balances to be zero, and scores the signed change in token 0. An empty arbitrage plan returns zero. Insufficient capital invalidates a step even when a later hop would replenish the balance.

Each swap debits the full input from the wallet and adds it to the input reserve. It computes the output as `floor(amount_in × (10000 − fee_bps) × reserve_out / (reserve_in × 10000 + amount_in × (10000 − fee_bps)))` and transfers that amount from the output reserve to the wallet. Reserves have to be positive and the fee must be below 10,000 bps. The evaluator rejects zero input, zero output, any amount below the minimum, and states that would overflow a 256-bit balance or reserve. A failed replay yields a structured error without a score.

The exact fee numerators sum `amount_in × fee_bps` per input token and use a denominator of 10,000. The reported output and profit already reflect the effect of these input fees.

## Execution costs and route limits

The `CostedProblem` envelope adds execution charges, route limits and a fee funding rule to the same market and objective. For example, this problem funds 100 input units and up to 50 settlement units for fees.

```json
{
  "problem": {
    "market": {
      "token_count": 2,
      "pools": [{"tokens": [0, 1], "reserves": ["1000", "1000"], "fee_bps": 30}]
    },
    "objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"exact": "100"}}
  },
  "limits": {"max_routes": 2, "max_pools": 1, "max_hops_per_route": 1},
  "charges": {
    "fixed_transaction": "7",
    "gas": {"base_units": 21, "per_swap_units": 5, "price_numerator": "1", "price_denominator": "3"}
  },
  "fee_funding": {"kind": "separate", "budget": "50"}
}
```

```json
{"routes": [{"swaps": [{"pool": 0, "token_in": 0, "amount_in": "100"}]}]}
```

Each route starts in the funded token, passes the full integer output to each next hop, and settles in the objective token. Each intermediate token and pool occurs at most once within the route. An arbitrage route closes in its starting token. Routes execute sequentially on the same reserves and wallet. Repeated pool use across routes counts once toward the distinct-pool limit and the per-pool charge. An empty plan incurs zero costs.

Fixed charges count the transaction, distinct pools and routes. Gas counts base, per-distinct-pool, per-route and per-swap units. Multiply the total units by the supplied rational price in settlement-token base units and round the charge up once. Pool fees already affect the replayed output, so net value deducts only the modeled fixed and gas charges from the gross score.

`separate` requires the quoted execution costs to fit the separate funded fee balance. Its default budget is the maximum amount representable by the model. Use an explicit budget to model finite fee funds. For same-token arbitrage, `{"kind":"from_capital"}` reserves all execution costs from the specified capital before the first swap. With either rule, `capital_for_trading` is the initial balance available to swaps. An exact-input order can settle at a negative net value. A valid empty at-most order or arbitrage has a zero net value.

## Protocol v1

The `protocol` module, Rust CLI, Python API, and benchmark runner accept the same envelopes. A problem or plan uses kind `standard` with a `Problem` or `TradePlan` in `data`. Kind `costed` carries a `CostedProblem` or `RoutePlan`.

```json
{
  "version": 1,
  "problem": {"kind": "standard", "data": {
    "market": {"token_count": 2, "pools": [{"tokens": [0, 1], "reserves": ["1000", "1000"], "fee_bps": 30}]},
    "objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"exact": "100"}}
  }}
}
```

```json
{
  "version": 1,
  "proposal": {"status": "candidate", "plan": {"kind": "standard", "data": {
    "swaps": [{"pool": 0, "token_in": 0, "amount_in": "100"}]
  }}}
}
```

A solver can also emit `{"version":1,"proposal":{"status":"no_candidate"}}`. The judge returns `verified` with the signed score and integer evaluation, `rejected` with a replay reason, or `no_candidate`. Only `verified` carries a score. A version or document error is reported by the calling API. The signed score has fields `negative` and `magnitude`, where `magnitude` is an exact hexadecimal string. For the example above it is `{"negative":false,"magnitude":"0x5a"}`. An executable empty plan and a no-candidate response have distinct verdicts.

Subprocess solvers read one UTF-8 instance from stdin through EOF and emit one submission document to stdout, followed by an optional newline. Send diagnostics to stderr. A subprocess submission contains only the proposal and version. Pool IDs are stable for that input. The evaluator applies the same version, fee, capital and settlement checks for every solver. [Python package](python.md) · [Benchmarks](benchmarks.md)

## Mixed markets and snapshots

The protocol v1 problem kind `market` carries `market`, `objective`, `limits`, and the optional `charges` and `fee_funding`. Use the `costed` plan kind and the existing `routes` format. Each element of `market.pools` is tagged as `constant_product`, `concentrated`, or `order_book`, with its pool object in `data`. A constant-product entry wraps the existing pool type. The concentrated entry below starts at a price of one with no initialized ticks in words −1 and 0.

```json
{
  "kind": "concentrated",
  "data": {
    "tokens": [0, 1],
    "fee_ppm": 500,
    "tick_spacing": 10,
    "state": {
      "sqrt_price_x96": "79228162514264337593543950336",
      "tick": 0,
      "liquidity": "1000000",
      "balances": ["1000000", "1000000"]
    },
    "window": {"first_word": -1, "last_word": 0, "ticks": []}
  }
}
```

Token order defines the direction and the units of the square-root price, which encodes `sqrt(token1/token0) × 2^96`. The compressed word of a tick is `floor(floor(tick / tick_spacing) / 256)`. A window includes every initialized tick in each word between its inclusive endpoints. Supply the ticks in ascending order as `{"index":10,"liquidity_net":"-250"}`. `liquidity_net` is a signed decimal string denoting the change when the price rises past that tick. An initialized tick with zero net liquidity can still affect rounding. Pool balances represent actual custody in token order and constrain settlement independently of the active liquidity.

A declared swap must settle its entire input. A step that needs a word outside the snapshot or reaches the price limit before consuming the input yields a replay error. The `market` verdict contains the gross score, execution charges, signed net value, final concentrated states, and the number of initialized ticks actually crossed. Pool fee numerators use the shared denominator of 10,000. Concentrated pool fees are rounded per step to whole input-token units before entering that ledger. The independent upper bound sums the initial custody of the settlement token and caps it at the amount type's maximum.

An `order_book` uses base and quote token IDs in that order. Each price is a number of quote-token units per `base_lot` base-token units. The bids descend, the asks ascend, and the top bid must be below the top ask when both sides have orders. Custody covers the displayed asks in base units and the displayed bids in quote units.

```json
{
  "kind": "order_book",
  "data": {
    "tokens": [0, 1],
    "balances": ["100", "500"],
    "book": {
      "base_lot": "2",
      "fee_bps": 10,
      "bids": [{"price":"9","lots":"50"}],
      "asks": [{"price":"11","lots":"50"}]
    }
  }
}
```

The taker spends `floor(input × (10000 − fee_bps) / 10000)`. The rest is the input-token fee. The spendable input must be fully covered by whole lots at the best remaining prices. An `at_most` order permits the solver to declare a smaller input for a route. Replay still requires every proposed swap to settle exactly. `order_book_states` reports the final cursor for each side of each order book. A cursor has a zero-based `level` and the `consumed_lots` at that level. A `level` equal to the number of price levels means that side is exhausted. Routes in one plan share both cursors and the book's balances. [Verification](verification.md#independent-references)

`market-diff` and `market-apply` use snapshots of the form `{"revision":"snapshot-a","market":{...}}`. A delta has `base_revision`, `revision`, and `updates`. An update names the positional `pool` ID and a `change`. Use `{"kind":"constant_product","reserves":["1000","1000"]}` for a reserve update. A `concentrated` change carries the next `state` and an optional `window` operation. `{"kind":"edit","upsert":[{"index":10,"liquidity_net":"-250"}],"remove":[20]}` edits individual ticks. `{"kind":"replace","window":{...}}` changes the covered words and supplies the complete new tick list. The core applies the whole delta after checking its base revision and changed pools. The input adapter assigns stable token and pool identities across snapshots. [Python snapshot API](python.md#solving-and-judging)

An `order_book` change carries the new `balances` and optional `bids` and `asks` operations. `{"kind":"edit","levels":[{"price":"9","lots":"0"}]}` removes an existing price. A positive `lots` value adds or updates its price. An edit can mention each price once. `{"kind":"replace","levels":[{"price":"8","lots":"49"}]}` supplies the complete sorted side. An omitted side retains its prior levels. Token order, lot size, and fee stay stable across a delta. Replace the snapshot to change those fields. [Sequenced order books](python.md#sequenced-order-books)

## Single-condition prediction markets

Use the protocol v1 `prediction` problem kind with a mixed `market`, an `objective`, and `limits` containing `max_steps` and `max_pools`. The condition has a collateral token and 2–256 distinct outcome tokens. `outstanding` gives the total supply per outcome, including holders outside the market snapshot. The initial wallet funding and all modeled pool custody must fit that supply. The escrow is in `locked_collateral`. An omitted `payout_numerators` means the condition is unresolved. A resolved condition uses the sum of the numerators as the denominator. Escrow must cover the largest outstanding outcome balance when unresolved and the weighted sum of outstanding claims when resolved.

```json
{
  "version": 1,
  "problem": {
    "kind": "prediction",
    "data": {
      "market": {"token_count": 4, "pools": []},
      "condition": {
        "collateral": 0,
        "outcomes": [1, 2, 3],
        "outstanding": ["0", "0", "0"],
        "locked_collateral": "0",
        "payout_numerators": ["2", "1", "0"]
      },
      "objective": {"kind": "arbitrage", "token": 0, "capital": "5"},
      "limits": {"max_steps": 2, "max_pools": 0}
    }
  }
}
```

Submit a `prediction` plan with ordered `steps`. A `swap` carries the existing swap object in `data`. `split` moves collateral into escrow and credits the specified amount of every outcome. `merge` debits that amount of each outcome and releases the same amount of collateral. `redeem` burns the entire wallet balance of each specified outcome and pays its resolved proportion rounded down independently. Supply distinct outcome IDs with positive holdings for redemption. A losing outcome can pay zero. All operations use the same wallet and market state. The objective retains the exact or at-most input rule and the requirement to dispose of intermediate balances.

```json
{
  "version": 1,
  "proposal": {
    "status": "candidate",
    "plan": {
      "kind": "prediction",
      "data": {"steps": [
        {"kind": "split", "data": {"amount": "5"}},
        {"kind": "redeem", "data": {"outcomes": [1, 2, 3]}}
      ]}
    }
  }
}
```

This plan returns four collateral units and leaves one in escrow. A merge of all three positions would return five. A nonempty ordered plan is counted as one bundle for `charges.fixed_per_route` and `gas.per_route_units`. Per-pool charges count distinct swap pools and `gas.per_swap_units` counts only swaps. Supply optional `settlement_gas` with `split_units`, `merge_units`, and `redeem_units` to price these operations through the same gas schedule. Fees are prefunded in the objective's settlement token. A verified result includes the final escrow, outstanding claims, pool and wallet balances, step count, and signed net value. The collateral upper bound adds initial escrow to market custody. Settlement in a mintable outcome token uses the maximum integer amount as its bound. [Verification](verification.md#independent-references)

`prediction-complete-set` accepts a collateral arbitrage objective and one `order_book` with tokens `[outcome, collateral]` for every outcome. The books must share a `base_lot` and have `fee_bps` equal to zero. The solver checks one buy-and-merge or split-and-sell bundle and proposes an empty plan when neither bundle earns positive net value. The judge supports the full `prediction` plan format for submissions from other solvers. [Verification](verification.md#independent-references)
