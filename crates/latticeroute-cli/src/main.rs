use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use latticeroute::market::{MarketSnapshot, SearchStatus};
use latticeroute::protocol::{
    ALGORITHMS, Algorithm, BuiltinSolver, DEFAULT_EXACT_NODES, Instance, Solver, Submission, judge,
    upper_bound,
};
use serde::{Serialize, de::DeserializeOwned};

#[derive(Parser)]
#[command(about = "Propose and independently replay integer trade plans")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read an instance and emit a versioned candidate or no-candidate response.
    Solve {
        #[arg(long)]
        solver: Algorithm,
        /// Input instance file, or - to read stdin.
        #[arg(long, default_value = "-")]
        input: PathBuf,
        #[arg(long, default_value_t = DEFAULT_EXACT_NODES)]
        exact_nodes: u64,
        /// Cooperative deadline for the mixed market solver, in milliseconds.
        #[arg(long)]
        time_limit_ms: Option<u64>,
        /// Emit timed-search measurements as JSON on stderr.
        #[arg(long, requires = "time_limit_ms")]
        timings: bool,
    },
    /// Independently replay a submission. One of the inputs may be - for stdin.
    Judge {
        instance: PathBuf,
        submission: PathBuf,
    },
    /// Compute a conservative integer upper bound for an instance.
    Bound {
        #[arg(default_value = "-")]
        instance: PathBuf,
    },
    /// Calculate a delta between two market snapshots with the same pool IDs.
    MarketDiff { base: PathBuf, next: PathBuf },
    /// Apply a market delta and emit the advanced snapshot.
    MarketApply { base: PathBuf, delta: PathBuf },
    /// List solver names accepted by solve.
    Solvers,
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T, Box<dyn Error>> {
    if path.as_os_str() == "-" {
        Ok(serde_json::from_reader(io::stdin().lock())?)
    } else {
        Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
    }
}

fn emit(result: &impl Serialize) -> Result<(), Box<dyn Error>> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, result)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

#[derive(Serialize)]
struct SolveTimings {
    status: SearchStatus,
    stages: u8,
    quote_requests: u64,
    input_read: Duration,
    input_parse: Duration,
    setup: Duration,
    search_and_build: Duration,
    verify: Duration,
    output_write: Duration,
    total: Duration,
}

fn solve_timed(
    solver: BuiltinSolver,
    path: &Path,
    limit: Duration,
    timings: bool,
) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let deadline = start
        .checked_add(limit)
        .ok_or("time limit exceeds the clock range")?;
    let bytes = if path.as_os_str() == "-" {
        let mut bytes = Vec::new();
        io::stdin().lock().read_to_end(&mut bytes)?;
        bytes
    } else {
        fs::read(path)?
    };
    let parsing = Instant::now();
    let instance: Instance = serde_json::from_slice(&bytes)?;
    drop(bytes);
    let solving = Instant::now();
    let run = solver.search_until(&instance, deadline)?;
    let writing = Instant::now();
    let mut profile = SolveTimings {
        status: run.status,
        stages: run.stages,
        quote_requests: run.stats.quote_requests,
        input_read: parsing - start,
        input_parse: solving - parsing,
        setup: run.setup,
        search_and_build: run.search_and_build,
        verify: run.verify,
        output_write: Duration::ZERO,
        total: Duration::ZERO,
    };
    emit(&Submission::from(run))?;
    let done = Instant::now();
    if timings {
        profile.output_write = done - writing;
        profile.total = done - start;
        let mut stderr = io::stderr().lock();
        serde_json::to_writer(&mut stderr, &profile)?;
        writeln!(stderr)?;
    }
    Ok(())
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
        Command::Solve {
            solver,
            input,
            exact_nodes,
            time_limit_ms,
            timings,
        } => {
            let solver = BuiltinSolver {
                algorithm: solver,
                exact_nodes,
            };
            if let Some(milliseconds) = time_limit_ms {
                solve_timed(solver, &input, Duration::from_millis(milliseconds), timings)
            } else {
                emit(&solver.solve(&read(&input)?)?)
            }
        }
        Command::Judge {
            instance,
            submission,
        } => {
            if instance.as_os_str() == "-" && submission.as_os_str() == "-" {
                return Err("judge can read only one input from stdin".into());
            }
            emit(&judge(&read(&instance)?, &read(&submission)?)?)
        }
        Command::Bound { instance } => emit(&upper_bound(&read(&instance)?)?),
        Command::MarketDiff { base, next } => {
            let before: MarketSnapshot = read(&base)?;
            emit(&before.diff(&read(&next)?)?)
        }
        Command::MarketApply { base, delta } => {
            let mut snapshot: MarketSnapshot = read(&base)?;
            snapshot.apply(&read(&delta)?)?;
            emit(&snapshot)
        }
        Command::Solvers => emit(&ALGORITHMS.iter().map(|&(name, _)| name).collect::<Vec<_>>()),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
