use std::{
    env,
    fs::File,
    io::{self, BufReader, BufWriter, Write},
    time::Instant,
};

use latticeroute::costs::{
    CostedEvaluation, CostedProblem, ExecutionCharges, HybridOptions, HybridResult, RoutePlan,
    VerifiedRoutePlan, evaluate_costed, solve_exact, solve_hybrid,
};
use latticeroute::dual::{self, DualOptions};
use latticeroute::{Objective, TokenId, TradePlan};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Case {
    name: String,
    family: String,
    variant: String,
    problem: CostedProblem,
    exact_nodes: Option<u64>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args_os().nth(1).ok_or("usage: rv_costs CASES.json")?;
    let cases: Vec<Case> = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let mut output = BufWriter::new(io::stdout().lock());
    for case in cases {
        serde_json::to_writer(&mut output, &compare(case)?)?;
        writeln!(output)?;
    }
    output.flush()?;
    Ok(())
}

fn compare(case: Case) -> Result<Value, Box<dyn std::error::Error>> {
    let p = &case.problem;
    let options = HybridOptions::default();
    let optimized = solve_hybrid(p, options)?;
    let gross_only = CostedProblem {
        charges: ExecutionCharges::default(),
        ..p.clone()
    };
    let gross = solve_hybrid(&gross_only, options)?;

    let gross_repriced = gross.best.as_ref().map_or_else(
        || json!({"status": "no_candidate"}),
        |best| price(p, &best.plan),
    );
    let exact = case
        .exact_nodes
        .map(|max_nodes| {
            let start = Instant::now();
            let result = solve_exact(p, max_nodes)?;
            Ok::<_, Box<dyn std::error::Error>>(json!({
                "status": result.status,
                "nodes": result.nodes,
                "upper_bound": result.upper_bound,
                "best": result.best.as_ref().map(score),
                "total_us": start.elapsed().as_secs_f64() * 1e6,
            }))
        })
        .transpose()?;
    let objective = match p.problem.objective {
        Objective::Swap { .. } => "swap",
        Objective::Arbitrage { .. } => "arbitrage",
    };
    Ok(json!({
        "name": case.name, "family": case.family, "variant": case.variant,
        "objective": objective,
        "market_pools": p.problem.market.pools.len(), "tokens": p.problem.market.token_count,
        "cost_aware": hybrid_json(&optimized),
        "gross_only": hybrid_json(&gross),
        "gross_repriced": gross_repriced,
        "phase1": phase1(p),
        "exact": exact,
    }))
}

fn hybrid_json(run: &HybridResult) -> Value {
    json!({
        "status": run.status, "nodes": run.nodes, "route_candidates": run.route_candidates,
        "best": run.best.as_ref().map(score),
        "integer_upper_bound": run.integer_upper_bound,
        "gross_dual": run.gross_dual,
        "net_dual_estimate": run.net_dual_estimate,
        "dual_status": run.dual_status, "dual_error": run.dual_error,
        "dual_us": run.timings.dual_solve.as_secs_f64() * 1e6,
        "search_and_build_us": run.timings.search_and_build.as_secs_f64() * 1e6,
        "verify_us": run.timings.verify.as_secs_f64() * 1e6,
        "total_us": run.timings.total.as_secs_f64() * 1e6,
    })
}

fn score(candidate: &VerifiedRoutePlan) -> Value {
    evaluation(&candidate.evaluation, &candidate.plan)
}

fn evaluation(e: &CostedEvaluation, plan: &RoutePlan) -> Value {
    let swaps: usize = plan.routes.iter().map(|r| r.swaps.len()).sum();
    json!({
        "net": e.net, "gross": e.gross.score, "charges": e.charges,
        "spent_input": e.gross.spent_input, "capital_for_trading": e.capital_for_trading,
        "routes": e.routes_used, "pools": e.gross.pools_used, "swaps": swaps,
        "lp_fee_numerators": e.gross.fee_numerators,
    })
}

fn price(p: &CostedProblem, plan: &RoutePlan) -> Value {
    let start = Instant::now();
    let result = evaluate_costed(p, plan);
    let elapsed = start.elapsed().as_secs_f64() * 1e6;
    match result {
        Ok(e) => json!({"status": "verified", "best": evaluation(&e, plan), "verify_us": elapsed}),
        Err(reason) => {
            json!({"status": "rejected", "reason": reason.to_string(), "verify_us": elapsed})
        }
    }
}

fn phase1(p: &CostedProblem) -> Value {
    let run = match dual::solve(&p.problem, DualOptions::default()) {
        Ok(run) => run,
        Err(error) => return json!({"status": "dual_error", "reason": error.to_string()}),
    };
    let mut row = match run.verified {
        Ok(candidate) => {
            let construction = Instant::now();
            let plan = group_routes(p, &candidate.plan);
            let regroup_us = construction.elapsed().as_secs_f64() * 1e6;
            let mut row = match plan {
                Some(plan) => price(p, &plan),
                None => {
                    json!({"status": "route_layout", "reason": "flat steps cannot be grouped into sequential simple routes"})
                }
            };
            row["regroup_us"] = json!(regroup_us);
            row
        }
        Err(error) => json!({"status": "no_candidate", "reason": error.to_string()}),
    };
    row["gross_dual"] = json!(run.dual.bound);
    row["dual_us"] = json!(run.timings.dual_solve.as_secs_f64() * 1e6);
    row["build_us"] = json!(run.timings.build_plan.as_secs_f64() * 1e6);
    row["gross_verify_us"] = json!(run.timings.verify.as_secs_f64() * 1e6);
    row["gross_total_us"] = json!(run.timings.total.as_secs_f64() * 1e6);
    row
}

fn group_routes(p: &CostedProblem, flat: &TradePlan) -> Option<RoutePlan> {
    let (source, target) = match p.problem.objective {
        Objective::Swap {
            token_in,
            token_out,
            ..
        } => (token_in, token_out),
        Objective::Arbitrage { token, .. } => (token, token),
    };
    let mut result = RoutePlan::default();
    let mut current = TradePlan::default();
    let mut token: TokenId = source;
    let mut amount = None;
    for &swap in &flat.swaps {
        if swap.token_in != token || amount.is_some_and(|expected| expected != swap.amount_in) {
            return None;
        }
        let pool = &p.problem.market.pools[swap.pool.0 as usize];
        let side = pool.tokens.iter().position(|&id| id == token)?;
        token = pool.tokens[1 - side];
        current.swaps.push(swap);
        if token == target {
            result.routes.push(std::mem::take(&mut current));
            token = source;
            amount = None;
        } else {
            // The Phase 1 builder sets each minimum to its exact snapshot quote.
            amount = Some(swap.min_amount_out);
        }
    }
    current.swaps.is_empty().then_some(result)
}
