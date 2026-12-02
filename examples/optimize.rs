use latticeroute::Problem;
use latticeroute::dual::{DualOptions, solve};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let problem: Problem = serde_json::from_str(
        r#"{
            "market": {
                "token_count": 2,
                "pools": [{"tokens":[0,1],"reserves":["100000000","200000000"],"fee_bps":30}]
            },
            "objective": {"kind":"swap","token_in":0,"token_out":1,"input":{"exact":"10000000"}}
        }"#,
    )?;
    let result = solve(&problem, DualOptions::default())?;
    println!(
        "Numerical upper estimate in output base units: {}",
        result.dual.bound.estimate
    );
    let verified = result.verified?;
    println!("{}", serde_json::to_string_pretty(&verified.plan)?);
    println!("Verified score = {:?}", verified.evaluation.score);
    Ok(())
}
