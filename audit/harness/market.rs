use std::error::Error;
use std::fs::File;
use std::hint::black_box;
use std::io::{self, BufReader, BufWriter, Write};
use std::time::Instant;

use latticeroute::protocol::{Instance, ProblemSpec};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Case {
    name: String,
    family: String,
    instance: Instance,
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("usage: rv_market CASES.json [REPETITIONS]")?;
    let repetitions = args
        .next()
        .map(|raw| raw.into_string().map_err(|_| "invalid repetition count"))
        .transpose()?
        .map(|raw| raw.parse::<usize>())
        .transpose()?
        .unwrap_or(128);
    if repetitions == 0 {
        return Err("repetition count must be positive".into());
    }
    let cases: Vec<Case> = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let mut output = BufWriter::new(io::stdout().lock());
    for case in cases {
        serde_json::to_writer(&mut output, &measure(case, repetitions)?)?;
        writeln!(output)?;
    }
    output.flush()?;
    Ok(())
}

fn measure(case: Case, repetitions: usize) -> Result<Value, Box<dyn Error>> {
    case.instance.validate()?;
    let ProblemSpec::Market(problem) = case.instance.problem else {
        return Err("expected a mixed-market case".into());
    };
    let mut solve_ns = Vec::with_capacity(repetitions);
    let mut judge_ns = Vec::with_capacity(repetitions);
    let mut last = None;
    for _ in 0..repetitions {
        let started = Instant::now();
        let plan = black_box(&problem).solve_direct()?;
        solve_ns.push(started.elapsed().as_nanos());
        if let Some(plan) = plan {
            let started = Instant::now();
            let evaluated = problem.evaluate(black_box(&plan))?;
            judge_ns.push(started.elapsed().as_nanos());
            last = Some((plan, evaluated));
        }
    }
    solve_ns.sort_unstable();
    judge_ns.sort_unstable();
    let mut row = last.map_or_else(
        || json!({"status": "no_candidate"}),
        |(plan, evaluated)| {
            json!({
                "status": "verified", "net": evaluated.net, "gross": evaluated.gross.score,
                "pools_used": evaluated.gross.pools_used, "charges": evaluated.charges,
                "pool": plan.routes.first().map(|r| r.swaps[0].pool),
                "ticks_crossed": evaluated.initialized_ticks_crossed,
            })
        },
    );
    row["name"] = json!(case.name);
    row["family"] = json!(case.family);
    row["repetitions"] = json!(repetitions);
    row["solve_ns_median"] = json!(solve_ns[solve_ns.len() / 2]);
    row["judge_ns_median"] = json!(judge_ns.get(judge_ns.len() / 2));
    Ok(row)
}
