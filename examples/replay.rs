use latticeroute::{
    Amount, ConstantProductPool, InputLimit, Market, Objective, PoolId, Problem, Swap, TokenId,
    TradePlan, evaluate,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let amount = Amount::from(100);
    let problem = Problem {
        market: Market {
            token_count: 2,
            pools: vec![ConstantProductPool {
                tokens: [TokenId(0), TokenId(1)],
                reserves: [Amount::from(1_000), Amount::from(1_000)],
                fee_bps: 30,
            }],
        },
        objective: Objective::Swap {
            token_in: TokenId(0),
            token_out: TokenId(1),
            input: InputLimit::Exact(amount),
        },
    };
    let plan = TradePlan {
        swaps: vec![Swap {
            pool: PoolId(0),
            token_in: TokenId(0),
            amount_in: amount,
            min_amount_out: Amount::from(90),
        }],
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&evaluate(&problem, &plan)?)?
    );
    Ok(())
}
