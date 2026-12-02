use std::{
    env,
    fs::File,
    io::{self, BufReader, BufWriter, Write},
};

use latticeroute::baseline::{BaselineError, BaselineRun};
use latticeroute::{EvaluationError, InputLimit, Objective};
use routeviz_core::algo::Outcome;
use rv_audit::dataset::{Dataset, scan_capital};
use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = env::args_os().nth(1).ok_or("usage: rv_score INPUT.json")?;
    let data: Dataset = serde_json::from_reader(BufReader::new(File::open(file)?))?;
    let mut output = BufWriter::new(io::stdout().lock());
    for instance in data.instances {
        let baseline = instance.graph.into_baseline()?;
        for query in instance.queries {
            let token_in = baseline.token_id(query.src)?;
            let token_out = baseline.token_id(query.dst)?;
            for (algorithm, raw) in query.results {
                let outcome = Outcome::from(raw.outcome);
                for (mode, input) in [
                    ("exact", InputLimit::Exact(query.amount_in)),
                    ("at_most", InputLimit::AtMost(query.amount_in)),
                ] {
                    let run = baseline.verify_outcome(
                        Objective::Swap {
                            token_in,
                            token_out,
                            input,
                        },
                        &outcome,
                    );
                    let row = json!({
                        "seed": instance.seed, "tokens": data.n_tokens, "market_pools": baseline.market().pools.len(),
                        "frac_pm": query.frac_pm, "mode": mode, "algorithm": algorithm,
                        "solve_us": raw.time_us, "replay": result_json(run),
                    });
                    serde_json::to_writer(&mut output, &row)?;
                    writeln!(output)?;
                }
            }
        }
        for scan in instance.scans {
            let token = baseline.token_id(scan.entry)?;
            let capital = scan_capital(baseline.market(), token);
            let outcome = Outcome::from(scan.result.outcome);
            let run = baseline.verify_outcome(Objective::Arbitrage { token, capital }, &outcome);
            let row = json!({
                "seed": instance.seed, "tokens": data.n_tokens, "market_pools": baseline.market().pools.len(),
                "entry": scan.entry, "mode": "arbitrage", "algorithm": "arb_scan", "capital": capital,
                "solve_us": scan.result.time_us, "replay": result_json(run),
            });
            serde_json::to_writer(&mut output, &row)?;
            writeln!(output)?;
        }
    }
    output.flush()?;
    Ok(())
}

fn result_json(run: BaselineRun) -> Value {
    let mut value = match run.result {
        Ok(Some(result)) => json!({
            "status": "verified",
            "score": result.evaluation.score,
            "pools_used": result.evaluation.pools_used,
            "swap_count": result.plan.swaps.len(),
            "spent_input": result.evaluation.spent_input,
            "fee_numerators": result.evaluation.fee_numerators,
        }),
        Ok(None) => json!({"status": "no_solution"}),
        Err(error) => {
            let status = match error {
                BaselineError::Overspent { .. } => "overspent",
                BaselineError::MissingHopAllocation { .. } => "missing_hop_allocation",
                BaselineError::InvalidPlan(EvaluationError::ExactInput { .. }) => {
                    "unspent_exact_input"
                }
                BaselineError::OutputMismatch { .. } => "output_mismatch",
                BaselineError::ObjectiveMismatch => "objective_mismatch",
                _ => "invalid",
            };
            json!({"status": status, "detail": error.to_string()})
        }
    };
    value["build_plan_us"] = json!(run.timings.build_plan.as_secs_f64() * 1e6);
    value["verify_us"] = json!(run.timings.verify.as_secs_f64() * 1e6);
    value
}
