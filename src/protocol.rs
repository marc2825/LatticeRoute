//! Versioned input, solver proposal, and independent evaluation for experiments.

use std::time::Instant;

use ruint::aliases::U384;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::costs::{
    CostedEvaluation, CostedProblem, NetValue, RoutePlan, conservation_upper_bound,
    evaluate_costed, solve_exact,
};
use crate::market::{MarketEvaluation, MarketProblem, MarketSearchOptions, TimedMarketSearchRun};
use crate::prediction::{PredictionEvaluation, PredictionPlan, PredictionProblem};
use crate::{Amount, Evaluation, Problem, TradePlan, evaluate};

#[cfg(feature = "routeviz-baseline")]
mod synthetic;
#[cfg(feature = "routeviz-baseline")]
pub use synthetic::{SyntheticObjective, generate};

pub const VERSION: u32 = 1;
pub const DEFAULT_EXACT_NODES: u64 = 200_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub version: u32,
    pub problem: ProblemSpec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ProblemSpec {
    Standard(Problem),
    Costed(Box<CostedProblem>),
    Market(Box<MarketProblem>),
    Prediction(Box<PredictionProblem>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub version: u32,
    pub proposal: Proposal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proposal {
    Candidate { plan: PlanSpec },
    NoCandidate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum PlanSpec {
    Standard(TradePlan),
    Costed(RoutePlan),
    Prediction(PredictionPlan),
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Judgment {
    Verified {
        score: NetValue,
        evaluation: EvaluationSpec,
    },
    NoCandidate,
    Rejected {
        reason: String,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum EvaluationSpec {
    Standard(Box<Evaluation>),
    Costed(Box<CostedEvaluation>),
    Market(Box<MarketEvaluation>),
    Prediction(Box<PredictionEvaluation>),
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ProtocolError {
    #[error("unsupported protocol version {0}, expected {VERSION}")]
    Version(u32),
    #[error("invalid problem: {0}")]
    InvalidProblem(String),
    #[error("unknown solver {0}")]
    UnknownSolver(String),
    #[error("the solver does not support this problem kind or objective")]
    UnsupportedProblem,
    #[error("solver failed: {0}")]
    Solver(String),
}

impl Instance {
    pub fn new(problem: ProblemSpec) -> Self {
        Self {
            version: VERSION,
            problem,
        }
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(self.version)?;
        match &self.problem {
            ProblemSpec::Standard(p) => p
                .validate()
                .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
            ProblemSpec::Costed(p) => p
                .validate()
                .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
            ProblemSpec::Market(p) => p
                .validate()
                .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
            ProblemSpec::Prediction(p) => p
                .validate()
                .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
        }
    }
}

impl Submission {
    pub fn candidate(plan: PlanSpec) -> Self {
        Self {
            version: VERSION,
            proposal: Proposal::Candidate { plan },
        }
    }

    pub fn no_candidate() -> Self {
        Self {
            version: VERSION,
            proposal: Proposal::NoCandidate,
        }
    }
}

impl From<TimedMarketSearchRun> for Submission {
    fn from(run: TimedMarketSearchRun) -> Self {
        run.best.map_or_else(Self::no_candidate, |best| {
            Self::candidate(PlanSpec::Costed(best.plan))
        })
    }
}

/// Evaluate only the executable plan. The submission format carries no score claims.
pub fn judge(instance: &Instance, submission: &Submission) -> Result<Judgment, ProtocolError> {
    instance.validate()?;
    check_version(submission.version)?;
    let Proposal::Candidate { plan } = &submission.proposal else {
        return Ok(Judgment::NoCandidate);
    };
    let result = match (&instance.problem, plan) {
        (ProblemSpec::Standard(problem), PlanSpec::Standard(plan)) => evaluate(problem, plan)
            .map(|e| Judgment::Verified {
                score: NetValue::from_gross(e.score, Amount::ZERO),
                evaluation: EvaluationSpec::Standard(Box::new(e)),
            })
            .map_err(|e| e.to_string()),
        (ProblemSpec::Costed(problem), PlanSpec::Costed(plan)) => evaluate_costed(problem, plan)
            .map(|e| Judgment::Verified {
                score: e.net,
                evaluation: EvaluationSpec::Costed(Box::new(e)),
            })
            .map_err(|e| e.to_string()),
        (ProblemSpec::Market(problem), PlanSpec::Costed(plan)) => problem
            .evaluate(plan)
            .map(|e| Judgment::Verified {
                score: e.net,
                evaluation: EvaluationSpec::Market(Box::new(e)),
            })
            .map_err(|e| e.to_string()),
        (ProblemSpec::Prediction(problem), PlanSpec::Prediction(plan)) => problem
            .evaluate(plan)
            .map(|e| Judgment::Verified {
                score: e.net,
                evaluation: EvaluationSpec::Prediction(Box::new(e)),
            })
            .map_err(|e| e.to_string()),
        _ => Err("the plan kind does not match the instance".into()),
    };
    Ok(result.unwrap_or_else(|reason| Judgment::Rejected { reason }))
}

/// A reserve-based integer upper bound in the settlement token's base units.
pub fn upper_bound(instance: &Instance) -> Result<NetValue, ProtocolError> {
    check_version(instance.version)?;
    match &instance.problem {
        ProblemSpec::Costed(problem) => conservation_upper_bound(problem)
            .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
        ProblemSpec::Market(problem) => problem
            .upper_bound()
            .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
        ProblemSpec::Prediction(problem) => problem
            .upper_bound()
            .map_err(|e| ProtocolError::InvalidProblem(e.to_string())),
        ProblemSpec::Standard(problem) => {
            problem
                .validate()
                .map_err(|e| ProtocolError::InvalidProblem(e.to_string()))?;
            let target = problem.objective.settlement_token();
            let sum = problem
                .market
                .pools
                .iter()
                .filter_map(|pool| {
                    pool.tokens
                        .iter()
                        .position(|&token| token == target)
                        .map(|side| U384::from(pool.reserves[side]))
                })
                .sum::<U384>();
            Ok(NetValue::difference(
                sum.min(U384::from(Amount::MAX)),
                U384::ZERO,
            ))
        }
    }
}

fn check_version(version: u32) -> Result<(), ProtocolError> {
    if version == VERSION {
        Ok(())
    } else {
        Err(ProtocolError::Version(version))
    }
}

/// An in-process solver produces a proposal for the same independent judge as subprocess plugins.
pub trait Solver {
    fn solve(&self, instance: &Instance) -> Result<Submission, ProtocolError>;
}

#[derive(Clone, Copy, Debug)]
pub enum Algorithm {
    Exact,
    MarketDirect,
    MarketSearch,
    MarketAdaptive,
    PredictionCompleteSet,
    #[cfg(feature = "dual")]
    Dual,
    #[cfg(feature = "dual")]
    Hybrid,
    #[cfg(feature = "dual")]
    GrossFirst,
    #[cfg(feature = "routeviz-baseline")]
    RouteViz(crate::baseline::Algorithm),
}

pub const ALGORITHMS: &[(&str, Algorithm)] = &[
    ("exact", Algorithm::Exact),
    ("market-direct", Algorithm::MarketDirect),
    ("market-search", Algorithm::MarketSearch),
    ("market-adaptive", Algorithm::MarketAdaptive),
    ("prediction-complete-set", Algorithm::PredictionCompleteSet),
    #[cfg(feature = "dual")]
    ("dual", Algorithm::Dual),
    #[cfg(feature = "dual")]
    ("hybrid", Algorithm::Hybrid),
    #[cfg(feature = "dual")]
    ("gross-first", Algorithm::GrossFirst),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-dijkstra",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::Dijkstra,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-bellman-ford",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::BellmanFord,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-amount-aware",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::AmountAware,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-split-dp",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::SplitDp,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-split-fw",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::SplitFw,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-prime",
        Algorithm::RouteViz(crate::baseline::Algorithm::Route(
            crate::baseline::RoutingAlgorithm::Prime,
        )),
    ),
    #[cfg(feature = "routeviz-baseline")]
    (
        "routeviz-arbitrage-scan",
        Algorithm::RouteViz(crate::baseline::Algorithm::ArbitrageScan),
    ),
];

impl std::str::FromStr for Algorithm {
    type Err = ProtocolError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        ALGORITHMS
            .iter()
            .find_map(|&(key, algo)| (key == name).then_some(algo))
            .ok_or_else(|| ProtocolError::UnknownSolver(name.to_owned()))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuiltinSolver {
    pub algorithm: Algorithm,
    pub exact_nodes: u64,
}

impl BuiltinSolver {
    pub fn new(algorithm: Algorithm) -> Self {
        Self {
            algorithm,
            exact_nodes: DEFAULT_EXACT_NODES,
        }
    }

    pub fn solve_until(
        &self,
        instance: &Instance,
        deadline: Instant,
    ) -> Result<Submission, ProtocolError> {
        self.search_until(instance, deadline).map(Submission::from)
    }

    /// Run the cooperative mixed-market search and return its measurements and verified plan.
    pub fn search_until(
        &self,
        instance: &Instance,
        deadline: Instant,
    ) -> Result<TimedMarketSearchRun, ProtocolError> {
        check_version(instance.version)?;
        let (Algorithm::MarketSearch | Algorithm::MarketAdaptive, ProblemSpec::Market(problem)) =
            (self.algorithm, &instance.problem)
        else {
            return Err(ProtocolError::UnsupportedProblem);
        };
        problem
            .solve_search_until(MarketSearchOptions::default(), deadline)
            .map_err(engine)
    }
}

impl Solver for BuiltinSolver {
    fn solve(&self, instance: &Instance) -> Result<Submission, ProtocolError> {
        instance.validate()?;
        let plan = match (self.algorithm, &instance.problem) {
            (Algorithm::Exact, ProblemSpec::Costed(p)) => solve_exact(p, self.exact_nodes)
                .map_err(engine)?
                .best
                .map(|b| PlanSpec::Costed(b.plan)),
            (Algorithm::MarketDirect, ProblemSpec::Market(p)) => {
                p.solve_direct().map_err(engine)?.map(PlanSpec::Costed)
            }
            (Algorithm::MarketSearch | Algorithm::MarketAdaptive, ProblemSpec::Market(p)) => {
                let options = MarketSearchOptions {
                    adaptive: matches!(self.algorithm, Algorithm::MarketAdaptive),
                    ..Default::default()
                };
                p.solve_search(options)
                    .map_err(engine)?
                    .best
                    .map(|best| PlanSpec::Costed(best.plan))
            }
            (Algorithm::PredictionCompleteSet, ProblemSpec::Prediction(p)) => Some(
                PlanSpec::Prediction(p.solve_complete_set().map_err(engine)?),
            ),
            #[cfg(feature = "dual")]
            (Algorithm::Dual, ProblemSpec::Standard(p)) => {
                crate::dual::solve(p, Default::default())
                    .map_err(engine)?
                    .verified
                    .ok()
                    .map(|b| PlanSpec::Standard(b.plan))
            }
            #[cfg(feature = "dual")]
            (Algorithm::Hybrid, ProblemSpec::Costed(p)) => {
                crate::costs::solve_hybrid(p, Default::default())
                    .map_err(engine)?
                    .best
                    .map(|b| PlanSpec::Costed(b.plan))
            }
            #[cfg(feature = "dual")]
            (Algorithm::GrossFirst, ProblemSpec::Costed(p)) => {
                let relaxed = CostedProblem {
                    charges: Default::default(),
                    ..p.as_ref().clone()
                };
                crate::costs::solve_hybrid(&relaxed, Default::default())
                    .map_err(engine)?
                    .best
                    .map(|b| PlanSpec::Costed(b.plan))
            }
            #[cfg(feature = "routeviz-baseline")]
            (Algorithm::RouteViz(algo), ProblemSpec::Standard(p)) => {
                use crate::{
                    Objective,
                    baseline::{Algorithm, RouteVizBaseline},
                };
                if !matches!(
                    (algo, p.objective),
                    (Algorithm::Route(_), Objective::Swap { .. })
                        | (Algorithm::ArbitrageScan, Objective::Arbitrage { .. })
                ) {
                    return Err(ProtocolError::UnsupportedProblem);
                }
                RouteVizBaseline::from_market(&p.market)
                    .map_err(engine)?
                    .solve(p.objective, algo)
                    .result
                    .map_err(engine)?
                    .map(|b| PlanSpec::Standard(b.plan))
            }
            _ => return Err(ProtocolError::UnsupportedProblem),
        };
        Ok(plan.map_or_else(Submission::no_candidate, Submission::candidate))
    }
}

fn engine(error: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::Solver(error.to_string())
}
