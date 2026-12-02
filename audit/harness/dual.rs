use std::{
    env,
    fs::File,
    io::{self, BufReader, BufWriter, Write},
};

use latticeroute::dual::{DualOptions, solve};
use latticeroute::{InputLimit, Market, Objective, Problem};
use rv_audit::dataset::{Dataset, scan_capital};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Case {
    name: String,
    problem: Problem,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let first = args.next().ok_or("usage: rv_dual [--suite] INPUT.json")?;
    let mut output = BufWriter::new(io::stdout().lock());
    if first == "--suite" {
        let path = args.next().ok_or("expected suite input path")?;
        let cases: Vec<Case> = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        for case in cases {
            emit_row(&mut output, &case.problem, json!({"name": case.name}))?;
        }
    } else {
        let data: Dataset = serde_json::from_reader(BufReader::new(File::open(first)?))?;
        for instance in data.instances {
            let baseline = instance.graph.into_baseline()?;
            let market = baseline.market();
            for query in instance.queries {
                let problem = Problem {
                    market: Market::clone(market),
                    objective: Objective::Swap {
                        token_in: baseline.token_id(query.src)?,
                        token_out: baseline.token_id(query.dst)?,
                        input: InputLimit::Exact(query.amount_in),
                    },
                };
                emit_row(
                    &mut output,
                    &problem,
                    json!({
                        "seed": instance.seed, "frac_pm": query.frac_pm,
                        "tokens": data.n_tokens, "mode": "exact",
                    }),
                )?;
            }
            for scan in instance.scans {
                let token = baseline.token_id(scan.entry)?;
                let problem = Problem {
                    market: Market::clone(market),
                    objective: Objective::Arbitrage {
                        token,
                        capital: scan_capital(market, token),
                    },
                };
                emit_row(
                    &mut output,
                    &problem,
                    json!({
                        "seed": instance.seed, "entry": scan.entry,
                        "tokens": data.n_tokens, "mode": "arbitrage",
                    }),
                )?;
            }
        }
    }
    output.flush()?;
    Ok(())
}

fn emit_row(
    output: &mut impl Write,
    problem: &Problem,
    mut row: Value,
) -> Result<(), Box<dyn std::error::Error>> {
    row["market_pools"] = json!(problem.market.pools.len());
    row["market_tokens"] = json!(problem.market.token_count);
    row["result"] = match solve(problem, DualOptions::default()) {
        Ok(run) => {
            let execution = match run.verified {
                Ok(verified) => json!({
                    "status": "verified", "score": verified.evaluation.score,
                    "spent_input": verified.evaluation.spent_input,
                    "pools_used": verified.evaluation.pools_used, "swap_count": verified.plan.swaps.len(),
                    "fee_numerators": verified.evaluation.fee_numerators,
                }),
                Err(error) => json!({"status": "no_verified_plan", "reason": error.to_string()}),
            };
            json!({
                "dual_status": run.dual.status,
                "upper_estimate": run.dual.bound.estimate,
                "iterations": run.dual.iterations,
                "projected_gradient_max": run.dual.projected_gradient_max,
                "continuous_pool_count": run.dual.trades.len(),
                "execution": execution,
                "numerical_gap": run.gap,
                "dual_us": run.timings.dual_solve.as_secs_f64() * 1e6,
                "build_us": run.timings.build_plan.as_secs_f64() * 1e6,
                "verify_us": run.timings.verify.as_secs_f64() * 1e6,
                "total_us": run.timings.total.as_secs_f64() * 1e6,
            })
        }
        Err(error) => json!({"dual_status": "error", "reason": error.to_string()}),
    };
    serde_json::to_writer(&mut *output, &row)?;
    writeln!(output)?;
    Ok(())
}
