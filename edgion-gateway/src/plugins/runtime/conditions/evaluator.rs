//! Condition evaluator for plugin conditional execution
//!
//! This module provides the logic to evaluate conditions at runtime
//! to determine whether a plugin should be executed or skipped.

use super::ip_refs::{BoundIpPredicate, IpConditionCompiler};
use crate::plugins::http::hmac_auth::{HmacVerifier, HmacVerifyOutcome};
use crate::plugins::runtime::body_gate::body_read_failure_result;
use crate::plugins::runtime::conditions::extract::{extract_jwt_claim_values, extract_mtls_values};
use crate::plugins::runtime::log::PluginLog;
use crate::plugins::runtime::session_adapter::key_value;
use crate::plugins::runtime::PluginSession;
use edgion_resources::common::KeyGet;
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::edgion_plugins::conditions::{
    AllOfGroup, AnyOfClause, Condition, ConditionSet, JwtClaimMatchCondition, KeyExistCondition, KeyMatchCondition,
    MatchCore, MtlsMatchCondition, PluginConditions, ProbabilityCondition, TimeRangeCondition,
};
use edgion_resources::resources::edgion_plugins::BodyRequirement;
use edgion_resources::timestamp::parse_rfc3339_bound;
use jiff::{SignedDuration, Timestamp};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Result of condition evaluation
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvaluationResult {
    /// Plugin should run
    Run,
    /// Plugin should be skipped
    Skip,
}

/// Result of condition evaluation with matched condition info
pub struct ConditionEvalResult<'a> {
    pub result: EvaluationResult,
    /// The action that caused skip: "skip" or "!run"
    pub action: &'static str,
    /// Stable, value-free cause descriptor.
    pub cause: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchState {
    True,
    False,
    /// A partial IP union missed; at least one optional member was unavailable.
    IncompleteMiss(edgion_resources::diagnostic::IpListUnavailable),
    Unresolved(Option<edgion_resources::diagnostic::IpListUnavailable>),
}

impl MatchState {
    const UNRESOLVED: Self = Self::Unresolved(None);

    /// Keep the first live dependency failure even if another leaf only reports a generic unresolved reference.
    fn retain_uncertainty(&mut self, next: Self) {
        let replace = match next {
            Self::Unresolved(Some(_)) => !matches!(self, Self::Unresolved(Some(_))),
            Self::IncompleteMiss(_) => matches!(self, Self::False | Self::Unresolved(None)),
            Self::Unresolved(None) => matches!(self, Self::True | Self::False),
            Self::True | Self::False => false,
        };
        if replace {
            *self = next;
        }
    }
}

pub(crate) struct SetEval<'a> {
    pub(crate) state: MatchState,
    pub(crate) cause: Option<&'a str>,
}

#[derive(Clone)]
struct CompiledTimeRangeCondition {
    // Signed time since the Unix epoch retains all four-digit RFC3339 years.
    after: Option<SignedDuration>,
    before: Option<SignedDuration>,
    negate: bool,
}

impl CompiledTimeRangeCondition {
    fn new(condition: &TimeRangeCondition) -> Self {
        Self {
            after: parse_time_range_bound(condition.after.as_deref()),
            before: parse_time_range_bound(condition.before.as_deref()),
            negate: condition.negate,
        }
    }

    fn evaluate(&self) -> bool {
        let now = Timestamp::now().as_duration();
        self.evaluate_at(&now)
    }

    fn evaluate_at(&self, now: &SignedDuration) -> bool {
        apply_negate(
            time_range_matches_at(now, self.after.as_ref(), self.before.as_ref()),
            self.negate,
        )
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum CompiledPredicate {
    RateLimitExceeded {
        alias: Box<str>,
        slot: Option<usize>,
    },
    Sync {
        condition: Condition,
        hmac: Option<Arc<HmacVerifier>>,
    },
    TimeRange(CompiledTimeRangeCondition),
    Ip {
        refs: Option<Arc<BoundIpPredicate>>,
        direct: bool,
        negate: bool,
    },
    HmacBody {
        verifier: Arc<HmacVerifier>,
        negate: bool,
    },
}

/// Gateway-owned, immutable representation of one schema condition.
#[derive(Clone)]
pub(crate) struct CompiledCondition {
    predicate: CompiledPredicate,
    descriptor: Box<str>,
    unresolved: bool,
}

impl CompiledCondition {
    fn compile(
        condition: &Condition,
        descriptor: String,
        body_requirement: Option<BodyRequirement>,
        ip: Option<&IpConditionCompiler<'_>>,
    ) -> Self {
        let mut unresolved = condition.has_unresolved_refs();
        let descriptor = condition_descriptor(&descriptor, condition);
        let predicate = match condition {
            Condition::DirectPeerIpMatch(config) | Condition::RemoteIpMatch(config) => {
                let refs = ip.and_then(|ip| ip.bind(&config.refs));
                unresolved |= refs.is_none();
                CompiledPredicate::Ip {
                    refs,
                    direct: matches!(condition, Condition::DirectPeerIpMatch(_)),
                    negate: config.negate,
                }
            }
            Condition::RateLimitExceeded(config) => CompiledPredicate::RateLimitExceeded {
                alias: config.plugin_alias.clone().into_boxed_str(),
                slot: None,
            },
            Condition::TimeRange(config) => CompiledPredicate::TimeRange(CompiledTimeRangeCondition::new(config)),
            Condition::HmacAuth(config) if config.validate_request_body && !unresolved => CompiledPredicate::HmacBody {
                verifier: Arc::new(HmacVerifier::new(config, body_requirement)),
                negate: config.negate,
            },
            _ => {
                // Initialize the private non-IP leaf without cloning the owning
                // condition set: IP bindings must retain their original nodes.
                let mut compiled = condition.clone();
                unresolved |= compiled.compile(0).is_err();
                CompiledPredicate::Sync {
                    hmac: match condition {
                        Condition::HmacAuth(config) if !unresolved => Some(Arc::new(HmacVerifier::new(config, None))),
                        _ => None,
                    },
                    condition: compiled,
                }
            }
        };
        Self {
            predicate,
            descriptor: descriptor.into(),
            unresolved,
        }
    }

    fn evaluate_sync(&self, session: &dyn PluginSession) -> MatchState {
        if self.unresolved {
            return MatchState::UNRESOLVED;
        }
        match &self.predicate {
            CompiledPredicate::Ip { refs, direct, negate } => {
                let address = if *direct {
                    session.direct_peer_ip()
                } else {
                    session.remote_ip()
                }
                .parse()
                .ok();
                refs.as_ref()
                    .map(|refs| refs.evaluate(session, address, *negate))
                    .unwrap_or(MatchState::UNRESOLVED)
            }
            CompiledPredicate::RateLimitExceeded { slot, .. } => {
                use crate::plugins::runtime::conditions::rate_limit_local_outcome::RateLimitLocalOutcome;
                match slot.map(|slot| session.rate_limit_local_outcome(slot)) {
                    Some(RateLimitLocalOutcome::Exceeded) => MatchState::True,
                    Some(RateLimitLocalOutcome::WithinLimit) => MatchState::False,
                    _ => MatchState::UNRESOLVED,
                }
            }
            CompiledPredicate::Sync { condition, hmac } => {
                let matched = match (condition, hmac) {
                    (Condition::HmacAuth(config), Some(verifier)) => apply_negate(
                        matches!(verifier.verify_headers(session), HmacVerifyOutcome::Verified { .. }),
                        config.negate,
                    ),
                    _ => condition.evaluate(session, None),
                };
                if matched {
                    MatchState::True
                } else {
                    MatchState::False
                }
            }
            CompiledPredicate::TimeRange(condition) => {
                if condition.evaluate() {
                    MatchState::True
                } else {
                    MatchState::False
                }
            }
            // A body predicate cannot be evaluated from a response/body-chunk
            // callback. Schema validation prevents this combination.
            CompiledPredicate::HmacBody { .. } => MatchState::UNRESOLVED,
        }
    }

    async fn evaluate_async(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> Result<MatchState, PluginRunningResult> {
        if self.unresolved {
            return Ok(MatchState::UNRESOLVED);
        }
        let CompiledPredicate::HmacBody { verifier, negate } = &self.predicate else {
            return Ok(self.evaluate_sync(session));
        };
        Ok(match verifier.verify(session).await {
            HmacVerifyOutcome::Verified { .. } => {
                if *negate {
                    MatchState::False
                } else {
                    MatchState::True
                }
            }
            HmacVerifyOutcome::NoMatch(_) | HmacVerifyOutcome::LogicalBodyLimit(_) => {
                if *negate {
                    MatchState::True
                } else {
                    MatchState::False
                }
            }
            HmacVerifyOutcome::ScanDeadlineExceeded(code) => {
                return Err(crate::plugins::runtime::body_gate::scan_deadline_failure(session, code))
            }
            HmacVerifyOutcome::CaptureFailure(error) | HmacVerifyOutcome::DigestReadFailure(error) => {
                return Err(body_read_failure_result(
                    session,
                    verifier.body_requirement(),
                    log,
                    &error,
                ));
            }
        })
    }

    pub(crate) fn descriptor(&self) -> &str {
        &self.descriptor
    }

    #[cfg(test)]
    fn hmac_credentials_ptr(&self) -> Option<*const ()> {
        match &self.predicate {
            CompiledPredicate::Sync {
                hmac: Some(verifier), ..
            }
            | CompiledPredicate::HmacBody { verifier, .. } => Some(verifier.credentials_ptr()),
            _ => None,
        }
    }
}

fn condition_descriptor(path: &str, condition: &Condition) -> String {
    match condition {
        Condition::KeyExist(value) => format!("{path}:keyExist:{}", value.key.as_log_str()),
        Condition::KeyMatch(value) => format!("{path}:keyMatch:{}", value.key.as_log_str()),
        Condition::SecretMatch(value) => format!("{path}:secretMatch:{}", value.key.as_log_str()),
        Condition::TimeRange(_) => format!("{path}:timeRange"),
        Condition::Probability(_) => format!("{path}:probability"),
        Condition::DirectPeerIpMatch(_) => format!("{path}:directPeerIpMatch"),
        Condition::RemoteIpMatch(_) => format!("{path}:remoteIpMatch"),
        Condition::HmacAuth(_) => format!("{path}:hmacAuth"),
        Condition::JwtClaimMatch(_) => format!("{path}:jwtClaimMatch"),
        Condition::MtlsMatch(_) => format!("{path}:mtlsMatch"),
        Condition::RateLimitExceeded(_) => format!("{path}:rateLimitExceeded"),
    }
}

#[derive(Clone)]
struct CompiledAllOf {
    name: Option<Box<str>>,
    descriptor: Box<str>,
    predicates: Vec<CompiledCondition>,
}

#[derive(Clone)]
enum CompiledSetKind {
    AllOf(CompiledAllOf),
    AnyOf(Vec<CompiledAnyOfClause>),
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum CompiledAnyOfClause {
    Condition(CompiledCondition),
    AllOf(CompiledAllOf),
}

/// One immutable, bounded-DNF evaluator shared by every Gateway consumer.
#[derive(Clone)]
pub(crate) struct CompiledConditionSet {
    kind: CompiledSetKind,
    atomic_count: usize,
    has_unresolved_refs: bool,
    has_ip: bool,
    has_paths: bool,
}

impl CompiledConditionSet {
    pub(crate) fn has_paths(&self) -> bool {
        self.has_paths
    }

    pub(crate) fn bind_paths(&mut self, cfg: &edgion_resources::path_normalization::PathNormalizationConfig) {
        if self.has_paths {
            self.visit_mut(&mut |predicate| {
                if let CompiledPredicate::Sync {
                    condition: Condition::KeyMatch(key),
                    ..
                } = &mut predicate.predicate
                {
                    key.bind_paths(cfg);
                }
            });
        }
    }

    fn visit_mut(&mut self, visitor: &mut impl FnMut(&mut CompiledCondition)) {
        match &mut self.kind {
            CompiledSetKind::AllOf(group) => group.predicates.iter_mut().for_each(visitor),
            CompiledSetKind::AnyOf(clauses) => {
                for clause in clauses {
                    match clause {
                        CompiledAnyOfClause::Condition(condition) => visitor(condition),
                        CompiledAnyOfClause::AllOf(group) => group.predicates.iter_mut().for_each(&mut *visitor),
                    }
                }
            }
        }
    }
    pub(crate) fn with_ip(
        set: &ConditionSet,
        prefix: &str,
        body_requirement: Option<BodyRequirement>,
        ip: Option<&IpConditionCompiler<'_>>,
    ) -> Self {
        let mut has_unresolved_refs = false;
        let has_ip = match set {
            ConditionSet::AllOf { all_of } => all_of
                .iter()
                .any(|condition| matches!(condition, Condition::DirectPeerIpMatch(_) | Condition::RemoteIpMatch(_))),
            ConditionSet::AnyOf { any_of } => any_of.iter().any(|clause| match clause {
                AnyOfClause::Condition(condition) => {
                    matches!(condition, Condition::DirectPeerIpMatch(_) | Condition::RemoteIpMatch(_))
                }
                AnyOfClause::AllOf(group) => group.all_of.iter().any(|condition| {
                    matches!(condition, Condition::DirectPeerIpMatch(_) | Condition::RemoteIpMatch(_))
                }),
            }),
        };
        let (kind, atomic_count) = match set {
            ConditionSet::AllOf { all_of } => {
                let group = compile_all_of(
                    all_of,
                    None,
                    format!("{prefix}.allOf"),
                    body_requirement,
                    &mut has_unresolved_refs,
                    ip,
                );
                let count = group.predicates.len();
                (CompiledSetKind::AllOf(group), count)
            }
            ConditionSet::AnyOf { any_of } => {
                let mut count = 0;
                let clauses = any_of
                    .iter()
                    .enumerate()
                    .map(|(index, clause)| match clause {
                        AnyOfClause::Condition(condition) => {
                            count += 1;
                            let compiled = CompiledCondition::compile(
                                condition,
                                format!("{prefix}.anyOf[{index}]"),
                                body_requirement.clone(),
                                ip,
                            );
                            has_unresolved_refs |= compiled.unresolved;
                            CompiledAnyOfClause::Condition(compiled)
                        }
                        AnyOfClause::AllOf(AllOfGroup { name, all_of }) => {
                            count += all_of.len();
                            CompiledAnyOfClause::AllOf(compile_all_of(
                                all_of,
                                name.as_deref(),
                                format!("{prefix}.anyOf[{index}].allOf"),
                                body_requirement.clone(),
                                &mut has_unresolved_refs,
                                ip,
                            ))
                        }
                    })
                    .collect();
                (CompiledSetKind::AnyOf(clauses), count)
            }
        };
        Self {
            kind,
            atomic_count,
            has_unresolved_refs,
            has_ip,
            has_paths: set.iter_conditions().any(|condition| matches!(condition, Condition::KeyMatch(c) if matches!(c.key, KeyGet::Path) && c.core.values.is_some())),
        }
    }

    fn ip_dependencies_available(&self, session: &dyn PluginSession) -> bool {
        if !self.has_ip {
            return true;
        }
        let available = |condition: &CompiledCondition| match &condition.predicate {
            CompiledPredicate::Ip { refs, .. } => {
                !condition.unresolved && refs.as_ref().is_some_and(|refs| refs.check(session).is_ok())
            }
            _ => true,
        };
        match &self.kind {
            CompiledSetKind::AllOf(group) => group.predicates.iter().all(available),
            CompiledSetKind::AnyOf(clauses) => clauses.iter().all(|clause| match clause {
                CompiledAnyOfClause::Condition(condition) => available(condition),
                CompiledAnyOfClause::AllOf(group) => group.predicates.iter().all(available),
            }),
        }
    }

    pub(crate) fn requires_config_data_view(&self) -> bool {
        self.has_ip
    }
    pub(crate) fn atomic_count(&self) -> usize {
        self.atomic_count
    }
    pub(crate) fn has_unresolved_refs(&self) -> bool {
        self.has_unresolved_refs
    }

    pub(crate) fn evaluate(
        &self,
        session: &dyn PluginSession,
        mut log: Option<&mut PluginLog>,
        emit: bool,
    ) -> SetEval<'_> {
        match &self.kind {
            CompiledSetKind::AllOf(group) => eval_all_of_sync(group, session, log, emit),
            CompiledSetKind::AnyOf(clauses) => {
                let mut state = MatchState::False;
                for clause in clauses {
                    let eval = match clause {
                        CompiledAnyOfClause::Condition(condition) => {
                            eval_atom_sync(condition, session, log.as_deref_mut(), emit)
                        }
                        CompiledAnyOfClause::AllOf(group) => eval_all_of_sync(group, session, log.as_deref_mut(), emit),
                    };
                    if eval.state == MatchState::True {
                        return eval;
                    }
                    state.retain_uncertainty(eval.state);
                }
                SetEval {
                    state,
                    cause: Some("anyOf:exhausted"),
                }
            }
        }
    }

    pub(crate) async fn evaluate_async<'a>(
        &'a self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
        emit: bool,
    ) -> Result<SetEval<'a>, PluginRunningResult> {
        match &self.kind {
            CompiledSetKind::AllOf(group) => eval_all_of_async(group, session, log, emit).await,
            CompiledSetKind::AnyOf(clauses) => {
                let mut state = MatchState::False;
                for clause in clauses {
                    let eval = match clause {
                        CompiledAnyOfClause::Condition(condition) => {
                            eval_atom_async(condition, session, log, emit).await?
                        }
                        CompiledAnyOfClause::AllOf(group) => eval_all_of_async(group, session, log, emit).await?,
                    };
                    if eval.state == MatchState::True {
                        return Ok(eval);
                    }
                    state.retain_uncertainty(eval.state);
                }
                Ok(SetEval {
                    state,
                    cause: Some("anyOf:exhausted"),
                })
            }
        }
    }
}

fn compile_all_of(
    conditions: &[Condition],
    name: Option<&str>,
    descriptor: String,
    body_requirement: Option<BodyRequirement>,
    unresolved: &mut bool,
    ip: Option<&IpConditionCompiler<'_>>,
) -> CompiledAllOf {
    let mut group_unresolved = false;
    let predicates = conditions
        .iter()
        .enumerate()
        .map(|(index, condition)| {
            let compiled = CompiledCondition::compile(
                condition,
                format!("{descriptor}[{index}]"),
                body_requirement.clone(),
                ip,
            );
            group_unresolved |= compiled.unresolved;
            compiled
        })
        .collect();
    *unresolved |= group_unresolved;
    CompiledAllOf {
        name: name.map(Into::into),
        descriptor: descriptor.into(),
        predicates,
    }
}

fn eval_atom_sync<'a>(
    condition: &'a CompiledCondition,
    session: &dyn PluginSession,
    log: Option<&mut PluginLog>,
    emit: bool,
) -> SetEval<'a> {
    let state = condition.evaluate_sync(session);
    if let MatchState::Unresolved(reason) = state {
        if let Some(log) = log {
            log.push_err(reason.map_or("condition reference unresolved", |reason| reason.code()));
        }
    } else if state == MatchState::True && emit {
        if let Some(log) = log {
            log.push(condition.descriptor());
        }
    }
    SetEval {
        state,
        cause: Some(condition.descriptor()),
    }
}

fn eval_all_of_sync<'a>(
    group: &'a CompiledAllOf,
    session: &dyn PluginSession,
    mut log: Option<&mut PluginLog>,
    emit: bool,
) -> SetEval<'a> {
    let mut state = MatchState::True;
    for predicate in &group.predicates {
        let eval = eval_atom_sync(predicate, session, log.as_deref_mut(), emit);
        if matches!(eval.state, MatchState::False | MatchState::IncompleteMiss(_)) {
            return eval;
        }
        state.retain_uncertainty(eval.state);
    }
    if matches!(state, MatchState::Unresolved(_)) {
        return SetEval {
            state,
            cause: Some(group.descriptor.as_ref()),
        };
    }
    if let (Some(name), Some(log)) = (&group.name, log) {
        log.push(name);
    }
    SetEval {
        state: MatchState::True,
        cause: Some(group.name.as_deref().unwrap_or(group.descriptor.as_ref())),
    }
}

async fn eval_atom_async<'a>(
    condition: &'a CompiledCondition,
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
    emit: bool,
) -> Result<SetEval<'a>, PluginRunningResult> {
    let state = condition.evaluate_async(session, log).await?;
    if let MatchState::Unresolved(reason) = state {
        log.push_err(reason.map_or("condition reference unresolved", |reason| reason.code()));
    } else if state == MatchState::True && emit {
        log.push(condition.descriptor());
    }
    Ok(SetEval {
        state,
        cause: Some(condition.descriptor()),
    })
}

async fn eval_all_of_async<'a>(
    group: &'a CompiledAllOf,
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
    emit: bool,
) -> Result<SetEval<'a>, PluginRunningResult> {
    let mut state = MatchState::True;
    for predicate in &group.predicates {
        let eval = eval_atom_async(predicate, session, log, emit).await?;
        if matches!(eval.state, MatchState::False | MatchState::IncompleteMiss(_)) {
            return Ok(eval);
        }
        state.retain_uncertainty(eval.state);
    }
    if matches!(state, MatchState::Unresolved(_)) {
        return Ok(SetEval {
            state,
            cause: Some(group.descriptor.as_ref()),
        });
    }
    if let Some(name) = &group.name {
        log.push(name);
    }
    Ok(SetEval {
        state: MatchState::True,
        cause: Some(group.name.as_deref().unwrap_or(group.descriptor.as_ref())),
    })
}

/// Compiled skip-first / run-second plugin container.
#[derive(Clone)]
pub(crate) struct CompiledPluginConditions {
    skip: Option<CompiledConditionSet>,
    run: Option<CompiledConditionSet>,
    atomic_count: usize,
    rate_limit_dependencies: Vec<Option<usize>>,
}

impl CompiledPluginConditions {
    pub(crate) fn has_paths(&self) -> bool {
        self.skip.as_ref().is_some_and(CompiledConditionSet::has_paths)
            || self.run.as_ref().is_some_and(CompiledConditionSet::has_paths)
    }

    pub(crate) fn bind_paths(&mut self, cfg: &edgion_resources::path_normalization::PathNormalizationConfig) {
        for set in [&mut self.skip, &mut self.run].into_iter().flatten() {
            set.bind_paths(cfg);
        }
    }

    pub(crate) fn new(conditions: PluginConditions) -> Self {
        Self::with_ip(&conditions, None)
    }
    pub(crate) fn with_ip(conditions: &PluginConditions, ip: Option<&IpConditionCompiler<'_>>) -> Self {
        let skip = conditions
            .skip
            .as_ref()
            .map(|set| CompiledConditionSet::with_ip(set, "skip", None, ip));
        let run = conditions
            .run
            .as_ref()
            .map(|set| CompiledConditionSet::with_ip(set, "run", None, ip));
        let atomic_count = skip.as_ref().map_or(0, CompiledConditionSet::atomic_count)
            + run.as_ref().map_or(0, CompiledConditionSet::atomic_count);
        let mut compiled = Self {
            skip,
            run,
            atomic_count,
            rate_limit_dependencies: Vec::new(),
        };
        compiled.bind_rate_limit_dependencies(&std::collections::HashMap::new());
        compiled
    }

    pub(crate) fn bind_rate_limit_dependencies(&mut self, aliases: &std::collections::HashMap<&str, usize>) {
        self.rate_limit_dependencies.clear();
        for set in [&mut self.skip, &mut self.run].into_iter().flatten() {
            set.visit_mut(&mut |condition| {
                if let CompiledPredicate::RateLimitExceeded { alias, slot } = &mut condition.predicate {
                    *slot = aliases.get(alias.as_ref()).copied();
                    self.rate_limit_dependencies.push(*slot);
                }
            });
        }
    }

    pub(crate) fn should_evaluate(&self) -> bool {
        self.skip.is_some() || self.run.is_some()
    }

    pub(crate) fn evaluate(&self, session: &dyn PluginSession) -> EvaluationResult {
        if self
            .skip
            .as_ref()
            .is_some_and(|set| set.evaluate(session, None, false).state == MatchState::True)
        {
            return EvaluationResult::Skip;
        }
        if self
            .run
            .as_ref()
            .is_some_and(|set| set.evaluate(session, None, false).state != MatchState::True)
        {
            return EvaluationResult::Skip;
        }
        EvaluationResult::Run
    }

    /// Preflight this observation's IP dependencies before a boolean shortcut can mask one.
    pub(crate) fn evaluate_dye(&self, session: &dyn PluginSession) -> EvaluationResult {
        if [&self.skip, &self.run]
            .into_iter()
            .flatten()
            .all(|set| set.ip_dependencies_available(session))
        {
            self.evaluate(session)
        } else {
            EvaluationResult::Skip
        }
    }

    pub(crate) fn evaluate_detail<'a>(
        &'a self,
        session: &dyn PluginSession,
        log: &mut PluginLog,
    ) -> ConditionEvalResult<'a> {
        let emit = self.atomic_count > 1;
        if let Some(skip) = &self.skip {
            let eval = skip.evaluate(session, Some(&mut *log), emit);
            if eval.state == MatchState::True {
                return ConditionEvalResult {
                    result: EvaluationResult::Skip,
                    action: "skip",
                    cause: eval.cause,
                };
            }
        }
        if let Some(run) = &self.run {
            let eval = run.evaluate(session, Some(&mut *log), emit);
            if eval.state != MatchState::True {
                return ConditionEvalResult {
                    result: EvaluationResult::Skip,
                    action: "!run",
                    cause: eval.cause,
                };
            }
        }
        ConditionEvalResult {
            result: EvaluationResult::Run,
            action: "",
            cause: None,
        }
    }

    pub(crate) async fn evaluate_detail_async<'a>(
        &'a self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> Result<ConditionEvalResult<'a>, PluginRunningResult> {
        use crate::plugins::runtime::conditions::rate_limit_local_outcome::RateLimitLocalOutcome;
        if self.rate_limit_dependencies.iter().any(|slot| {
            slot.is_none_or(|slot| session.rate_limit_local_outcome(slot) == RateLimitLocalOutcome::NotEvaluated)
        }) {
            log.push_err("local outcome unavailable");
            return Err(PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            });
        }
        let emit = self.atomic_count > 1;
        if let Some(skip) = &self.skip {
            let eval = skip.evaluate_async(session, log, emit).await?;
            if eval.state == MatchState::True {
                return Ok(ConditionEvalResult {
                    result: EvaluationResult::Skip,
                    action: "skip",
                    cause: eval.cause,
                });
            }
        }
        if let Some(run) = &self.run {
            let eval = run.evaluate_async(session, log, emit).await?;
            if eval.state != MatchState::True {
                return Ok(ConditionEvalResult {
                    result: EvaluationResult::Skip,
                    action: "!run",
                    cause: eval.cause,
                });
            }
        }
        Ok(ConditionEvalResult {
            result: EvaluationResult::Run,
            action: "",
            cause: None,
        })
    }
}

pub(crate) trait PluginConditionsExt {
    fn has_unresolved_refs(&self) -> bool;
    #[cfg(test)]
    fn evaluate(&self, session: &dyn PluginSession) -> EvaluationResult;
    #[cfg(test)]
    fn evaluate_detail<'a>(&self, session: &dyn PluginSession, log: &'a mut PluginLog) -> ConditionEvalResult<'a>;
}

pub(crate) trait ConditionExt {
    fn evaluate(&self, session: &dyn PluginSession, log: Option<&mut PluginLog>) -> bool;
    fn has_unresolved_refs(&self) -> bool;
}

pub(crate) trait KeyExistConditionExt {
    fn evaluate(&self, session: &dyn PluginSession) -> bool;
}

pub(crate) trait KeyMatchConditionExt {
    fn evaluate(&self, session: &dyn PluginSession, log: Option<&mut PluginLog>) -> bool;
    fn match_value(&self, value: &str, log: Option<&mut PluginLog>) -> bool;
}

pub(crate) trait TimeRangeConditionExt {
    fn evaluate(&self) -> bool;
}

pub(crate) trait ProbabilityConditionExt {
    fn evaluate(&self, session: &dyn PluginSession) -> bool;
}

impl PluginConditionsExt for PluginConditions {
    fn has_unresolved_refs(&self) -> bool {
        self.skip.as_ref().is_some_and(condition_set_has_unresolved)
            || self.run.as_ref().is_some_and(condition_set_has_unresolved)
    }

    #[cfg(test)]
    fn evaluate(&self, session: &dyn PluginSession) -> EvaluationResult {
        CompiledPluginConditions::new(self.clone()).evaluate(session)
    }

    #[cfg(test)]
    fn evaluate_detail<'a>(&self, session: &dyn PluginSession, log: &'a mut PluginLog) -> ConditionEvalResult<'a> {
        // Test-only convenience retains the compiled snapshot for the duration
        // of this call; callers only assert the copied decision fields.
        let compiled = CompiledPluginConditions::new(self.clone());
        let eval = compiled.evaluate_detail(session, log);
        ConditionEvalResult {
            result: eval.result,
            action: eval.action,
            cause: None,
        }
    }
}

pub(crate) fn condition_set_has_unresolved(set: &ConditionSet) -> bool {
    match set {
        ConditionSet::AllOf { all_of } => all_of.iter().any(ConditionExt::has_unresolved_refs),
        ConditionSet::AnyOf { any_of } => any_of.iter().any(|clause| match clause {
            AnyOfClause::Condition(condition) => condition.has_unresolved_refs(),
            AnyOfClause::AllOf(group) => group.all_of.iter().any(ConditionExt::has_unresolved_refs),
        }),
    }
}

impl ConditionExt for Condition {
    /// Evaluate a single condition. Pass `None` to suppress PluginLog writes
    /// (body-stage / dye); pass `Some(log)` on the request/response path.
    ///
    /// On a match, if `log` is `Some`, push the compiled descriptor. A
    /// non-match logs nothing. This keeps `Option<&mut PluginLog>` (required
    /// deviation from the PROGRAM `&mut PluginLog` wording): body/dye must
    /// stay silent — per-chunk `push` would explode volume and violate the
    /// body-phase 🔴 (no PluginLog).
    fn evaluate(&self, session: &dyn PluginSession, mut log: Option<&mut PluginLog>) -> bool {
        // Resolution failure is not a normal non-match and must never be
        // inverted by `negate`. Consumer-specific policy decides whether this
        // fixed non-match rejects the request or permits another candidate.
        if self.has_unresolved_refs() {
            return false;
        }
        let matched = match self {
            Condition::KeyExist(c) => c.evaluate(session),
            Condition::KeyMatch(c) => c.evaluate(session, log.as_deref_mut()),
            Condition::TimeRange(c) => c.evaluate(),
            Condition::Probability(c) => c.evaluate(session),
            Condition::SecretMatch(c) => evaluate_secret_match(c, session),
            Condition::DirectPeerIpMatch(_) => false,
            Condition::RemoteIpMatch(_) => false,
            // Runtime HMAC evaluation is available only through
            // CompiledCondition, which owns the snapshot verifier.
            Condition::HmacAuth(_) => false,
            Condition::JwtClaimMatch(c) => evaluate_jwt_claim_match(c, session, log.as_deref_mut()),
            Condition::MtlsMatch(c) => evaluate_mtls_match(c, session, log),
            // This request-only predicate requires a bound Gateway slot.
            Condition::RateLimitExceeded(_) => false,
        };
        matched
    }

    fn has_unresolved_refs(&self) -> bool {
        match self {
            Condition::SecretMatch(condition) => condition.resolved_values.is_none(),
            Condition::DirectPeerIpMatch(condition) | Condition::RemoteIpMatch(condition) => {
                condition.refs.invalid_input
            }
            Condition::HmacAuth(condition) => {
                condition
                    .secret_groups
                    .as_ref()
                    .is_some_and(|groups| !groups.is_empty())
                    && condition
                        .resolved_credentials
                        .as_ref()
                        .is_none_or(|credentials| credentials.is_empty())
            }
            _ => false,
        }
    }
}

fn evaluate_secret_match(
    condition: &edgion_resources::resources::edgion_plugins::conditions::SecretMatchCondition,
    session: &dyn PluginSession,
) -> bool {
    use subtle::ConstantTimeEq;
    let Some(actual) = key_value(session, &condition.key) else {
        return apply_negate(false, condition.negate);
    };
    let base = condition.resolved_values.as_ref().is_some_and(|expected| {
        expected
            .iter()
            .any(|candidate| candidate.len() == actual.len() && candidate.as_bytes().ct_eq(actual.as_bytes()).into())
    });
    apply_negate(base, condition.negate)
}

fn evaluate_jwt_claim_match(
    condition: &JwtClaimMatchCondition,
    session: &dyn PluginSession,
    log: Option<&mut PluginLog>,
) -> bool {
    evaluate_multi_match(
        &condition.core,
        extract_jwt_claim_values(session, &condition.claim),
        condition.negate,
        log,
    )
}

fn evaluate_mtls_match(
    condition: &MtlsMatchCondition,
    session: &dyn PluginSession,
    log: Option<&mut PluginLog>,
) -> bool {
    evaluate_multi_match(
        &condition.core,
        extract_mtls_values(session, condition.field, condition.san_type.as_ref()),
        condition.negate,
        log,
    )
}

/// Any candidate matching MatchCore is base true. Empty candidates are missing
/// (base false), then negate.
fn evaluate_multi_match(
    core: &MatchCore,
    candidates: impl IntoIterator<Item = impl AsRef<str>>,
    negate: bool,
    log: Option<&mut PluginLog>,
) -> bool {
    let mut present = false;
    let base = candidates.into_iter().any(|value| {
        present = true;
        core.matches(value.as_ref())
    });
    if present && !base && core.has_uncompiled_regex() {
        if let Some(log) = log {
            log.push_err("regex not compiled");
        }
    }
    apply_negate(base, negate)
}

fn apply_negate(base: bool, negate: bool) -> bool {
    if negate {
        !base
    } else {
        base
    }
}

fn parse_time_range_bound(bound: Option<&str>) -> Option<SignedDuration> {
    bound.and_then(|value| parse_rfc3339_bound(value).ok())
}

fn time_range_matches_at(
    now: &SignedDuration,
    after: Option<&SignedDuration>,
    before: Option<&SignedDuration>,
) -> bool {
    after.is_none_or(|after| now >= after) && before.is_none_or(|before| now < before)
}

/// Values (exact / HashSet / case fold) OR compiled regex. Logs when regex was configured but not compiled.
fn match_core(core: &MatchCore, value: &str, log: Option<&mut PluginLog>) -> bool {
    if core.matches(value) {
        return true;
    }
    if core.has_uncompiled_regex() {
        if let Some(log) = log {
            log.push_err("regex not compiled");
        }
    }
    false
}

impl KeyExistConditionExt for KeyExistCondition {
    fn evaluate(&self, session: &dyn PluginSession) -> bool {
        let exists = match &self.key {
            // The composite exists whenever RemoteIp does, including an empty path.
            KeyGet::RemoteIpAndPath => !session.remote_ip().is_empty(),
            _ => key_value(session, &self.key).is_some(),
        };
        apply_negate(exists, self.negate)
    }
}

impl KeyMatchConditionExt for KeyMatchCondition {
    fn evaluate(&self, session: &dyn PluginSession, log: Option<&mut PluginLog>) -> bool {
        let Some(value) = key_value(session, &self.key) else {
            return apply_negate(false, self.negate);
        };
        self.match_value(&value, log)
    }

    /// Check if a value matches any of the configured patterns, then apply negate.
    fn match_value(&self, value: &str, log: Option<&mut PluginLog>) -> bool {
        apply_negate(match_core(&self.core, value, log), self.negate)
    }
}

impl TimeRangeConditionExt for TimeRangeCondition {
    /// Evaluate time range condition
    fn evaluate(&self) -> bool {
        let now = Timestamp::now().as_duration();
        let after = parse_time_range_bound(self.after.as_deref());
        let before = parse_time_range_bound(self.before.as_deref());
        apply_negate(
            time_range_matches_at(&now, after.as_ref(), before.as_ref()),
            self.negate,
        )
    }
}

impl ProbabilityConditionExt for ProbabilityCondition {
    fn evaluate(&self, session: &dyn PluginSession) -> bool {
        // Clamp ratio to valid range
        let ratio = self.ratio.clamp(0.0, 1.0);

        let base = if ratio <= 0.0 {
            false
        } else if ratio >= 1.0 {
            true
        } else if let Some(key) = &self.key {
            if let Some(key_value) = key_value(session, key) {
                // Use hash for deterministic sampling
                let mut hasher = DefaultHasher::new();
                key_value.hash(&mut hasher);
                let hash = hasher.finish();
                let normalized = (hash as f64) / (u64::MAX as f64);
                normalized < ratio
            } else {
                rand::random::<f64>() < ratio
            }
        } else {
            rand::random::<f64>() < ratio
        };

        apply_negate(base, self.negate)
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/runtime/conditions/evaluator_test.rs"]
mod tests;
