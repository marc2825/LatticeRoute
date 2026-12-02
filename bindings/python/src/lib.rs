use std::time::{Duration, Instant};

use latticeroute::market::{MarketSearch, MarketSearchOptions, MarketSnapshot};
use latticeroute::protocol::{
    self, ALGORITHMS, BuiltinSolver, DEFAULT_EXACT_NODES, Solver, SyntheticObjective, VERSION,
};
use pyo3::{exceptions::PyValueError, prelude::*};
use serde::{Serialize, de::DeserializeOwned};

fn invalid(reason: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(reason.to_string())
}

fn decode<T: DeserializeOwned>(json: &str) -> PyResult<T> {
    serde_json::from_str(json).map_err(invalid)
}

fn encode(value: &impl Serialize) -> PyResult<String> {
    serde_json::to_string(value).map_err(invalid)
}

#[pyfunction]
fn solvers() -> Vec<&'static str> {
    ALGORITHMS.iter().map(|&(name, _)| name).collect()
}

#[pyfunction]
#[pyo3(signature = (instance_json, solver, exact_nodes=DEFAULT_EXACT_NODES))]
fn solve(py: Python<'_>, instance_json: &str, solver: &str, exact_nodes: u64) -> PyResult<String> {
    py.detach(|| {
        let solver = BuiltinSolver {
            algorithm: solver.parse().map_err(invalid)?,
            exact_nodes,
        };
        encode(&solver.solve(&decode(instance_json)?).map_err(invalid)?)
    })
}

#[pyfunction]
fn judge(py: Python<'_>, instance_json: &str, submission_json: &str) -> PyResult<String> {
    py.detach(|| {
        let judgment =
            protocol::judge(&decode(instance_json)?, &decode(submission_json)?).map_err(invalid)?;
        encode(&judgment)
    })
}

#[pyfunction]
fn upper_bound(py: Python<'_>, instance_json: &str) -> PyResult<String> {
    py.detach(|| encode(&protocol::upper_bound(&decode(instance_json)?).map_err(invalid)?))
}

#[pyfunction]
fn market_diff(py: Python<'_>, before_json: &str, after_json: &str) -> PyResult<String> {
    py.detach(|| {
        let before: MarketSnapshot = decode(before_json)?;
        encode(&before.diff(&decode(after_json)?).map_err(invalid)?)
    })
}

#[pyfunction]
fn market_apply(py: Python<'_>, snapshot_json: &str, delta_json: &str) -> PyResult<String> {
    py.detach(|| {
        let mut snapshot: MarketSnapshot = decode(snapshot_json)?;
        snapshot.apply(&decode(delta_json)?).map_err(invalid)?;
        encode(&snapshot)
    })
}

#[pyfunction]
fn market_advance(py: Python<'_>, snapshot_json: &str, delta_json: &str) -> PyResult<String> {
    py.detach(|| {
        let mut snapshot: MarketSnapshot = decode(snapshot_json)?;
        let undo = snapshot
            .apply_with_undo(&decode(delta_json)?)
            .map_err(invalid)?;
        encode(&(snapshot, undo))
    })
}

#[pyclass(name = "MarketSearch")]
struct SearchSession(MarketSearch);

#[pymethods]
impl SearchSession {
    #[new]
    fn new(snapshot_json: &str) -> PyResult<Self> {
        Ok(Self(MarketSearch::new(decode(snapshot_json)?)))
    }

    #[getter]
    fn revision(&self) -> String {
        self.0.snapshot().revision().to_owned()
    }

    #[pyo3(signature = (request_json, max_quotes=None, adaptive=false))]
    fn solve(
        &mut self,
        py: Python<'_>,
        request_json: &str,
        max_quotes: Option<u64>,
        adaptive: bool,
    ) -> PyResult<String> {
        py.detach(|| {
            let mut options = MarketSearchOptions {
                adaptive,
                ..Default::default()
            };
            if let Some(limit) = max_quotes {
                options.max_quotes = limit;
            }
            encode(
                &self
                    .0
                    .solve(decode(request_json)?, options)
                    .map_err(invalid)?,
            )
        })
    }

    fn apply(&mut self, py: Python<'_>, delta_json: &str) -> PyResult<String> {
        py.detach(|| encode(&self.0.apply(&decode(delta_json)?).map_err(invalid)?))
    }

    #[pyo3(signature = (request_json, time_limit_ms, max_quotes=None))]
    fn solve_for(
        &mut self,
        py: Python<'_>,
        request_json: &str,
        time_limit_ms: u64,
        max_quotes: Option<u64>,
    ) -> PyResult<String> {
        py.detach(|| {
            let deadline = Instant::now()
                .checked_add(Duration::from_millis(time_limit_ms))
                .ok_or_else(|| invalid("time limit exceeds the clock range"))?;
            let mut options = MarketSearchOptions::default();
            if let Some(limit) = max_quotes {
                options.max_quotes = limit;
            }
            encode(
                &self
                    .0
                    .solve_until(decode(request_json)?, options, deadline)
                    .map_err(invalid)?,
            )
        })
    }
}

#[pyfunction]
fn generate(
    py: Python<'_>,
    seed: u64,
    tokens: u32,
    objective: &str,
    costed: bool,
) -> PyResult<String> {
    let kind = match objective {
        "swap_exact" => SyntheticObjective::ExactSwap,
        "swap_at_most" => SyntheticObjective::AtMostSwap,
        "arbitrage" => SyntheticObjective::Arbitrage,
        _ => {
            return Err(invalid(
                "objective must be swap_exact, swap_at_most or arbitrage",
            ));
        }
    };
    py.detach(|| encode(&protocol::generate(seed, tokens, kind, costed).map_err(invalid)?))
}

#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("VERSION", VERSION)?;
    module.add("DEFAULT_EXACT_NODES", DEFAULT_EXACT_NODES)?;
    module.add_function(wrap_pyfunction!(solvers, module)?)?;
    module.add_function(wrap_pyfunction!(solve, module)?)?;
    module.add_function(wrap_pyfunction!(judge, module)?)?;
    module.add_function(wrap_pyfunction!(upper_bound, module)?)?;
    module.add_function(wrap_pyfunction!(market_diff, module)?)?;
    module.add_function(wrap_pyfunction!(market_apply, module)?)?;
    module.add_function(wrap_pyfunction!(market_advance, module)?)?;
    module.add_class::<SearchSession>()?;
    module.add_function(wrap_pyfunction!(generate, module)?)?;
    Ok(())
}
