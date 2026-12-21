//! A single execution loop for each HTTP stage. Only the outer dispatch
//! owns protocol termination and drains the stage's pending resource logs.

use super::{check_response_stage_terminate, elapsed_micros, PingoraSessionAdapter, PluginRuntime, RequestIdPhase};
use crate::plugins::runtime::log::{EdgionPluginsLogToken, PluginLog, PluginLogMode};
use crate::plugins::runtime::traits::{PluginSession, RequestFilter};
use edgion_resources::filters::PluginRunningResult;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(in crate::plugins::runtime) enum Dispatch<'a, 's> {
    Stage {
        adapter: &'a mut PingoraSessionAdapter<'s>,
        logs: &'a mut Vec<PluginLog>,
    },
    Extension {
        session: &'a mut dyn PluginSession,
        token: EdgionPluginsLogToken,
    },
}

struct Entry<'a> {
    log: PluginLog,
    started: Option<Instant>,
    mode: PluginLogMode<'a>,
}

impl<'a> Entry<'a> {
    fn start(mode: PluginLogMode<'a>, metadata: impl FnOnce() -> PluginLog) -> Self {
        let log = if matches!(mode, PluginLogMode::Suppressed | PluginLogMode::Companion(_)) {
            PluginLog::disabled()
        } else {
            metadata()
        };
        Self {
            log,
            started: matches!(mode, PluginLogMode::Timed | PluginLogMode::Companion(_)).then(Instant::now),
            mode,
        }
    }

    fn finish(&mut self) {
        self.log.time_cost = self.started.map(elapsed_micros);
    }
}

impl Dispatch<'_, '_> {
    fn session(&mut self) -> &mut dyn PluginSession {
        match self {
            Self::Stage { adapter, .. } => *adapter,
            Self::Extension { session, .. } => *session,
        }
    }

    fn push(&mut self, entry: Entry<'_>, count: usize) {
        match entry.mode {
            PluginLogMode::Suppressed => return,
            PluginLogMode::Companion(identity) => {
                if let Some(elapsed) = entry.log.time_cost {
                    self.session().record_companion_timing(identity, elapsed);
                }
                return;
            }
            PluginLogMode::Timed | PluginLogMode::Reference => {}
        }
        match self {
            Self::Stage { logs, .. } => {
                if logs.is_empty() {
                    logs.reserve(count);
                }
                logs.push(entry.log);
            }
            Self::Extension { session, token } => session.push_to_edgion_plugins_log(token, entry.log),
        }
    }

    fn deny_response_ip(&mut self) -> PluginRunningResult {
        let denial = PluginRunningResult::ErrResponse {
            status: 500,
            body: None,
        };
        let Self::Stage { adapter, logs } = self else {
            return denial;
        };
        let mut log = PluginLog::new("IpList");
        check_response_stage_terminate(denial, &mut log, adapter);
        adapter.set_terminate();
        logs.push(log);
        // The adapter has consumed the denial. No result remains to propagate.
        PluginRunningResult::GoodNext
    }
    /// A nested result crosses the reference unchanged. Only the outer
    /// adapter may stage a local reply, and its diagnostic belongs to this
    /// entry even when the entry's automatic log is suppressed.
    fn finish_response(
        &mut self,
        mut entry: Entry<'_>,
        result: PluginRunningResult,
        count: usize,
    ) -> Option<PluginRunningResult> {
        entry.finish();
        let stop = match result {
            PluginRunningResult::GoodNext | PluginRunningResult::Nothing => None,
            terminal => match self {
                Self::Extension { .. } => Some(terminal),
                Self::Stage { adapter, .. } => {
                    check_response_stage_terminate(terminal, &mut entry.log, adapter);
                    adapter.set_terminate();
                    Some(PluginRunningResult::GoodNext)
                }
            },
        };
        self.push(entry, count);
        stop
    }
}

impl PluginRuntime {
    pub(in crate::plugins::runtime) async fn run_referenced_request(
        &self,
        session: &mut dyn PluginSession,
        token: EdgionPluginsLogToken,
    ) -> PluginRunningResult {
        self.run_request_chain(
            &self.request_plugins,
            RequestIdPhase::Normal,
            Dispatch::Extension { session, token },
        )
        .await
    }

    pub(super) async fn run_request_chain(
        &self,
        filters: &[Arc<dyn RequestFilter>],
        phase: RequestIdPhase,
        mut dispatch: Dispatch<'_, '_>,
    ) -> PluginRunningResult {
        let unavailable = !self.policy_blocked() && !self.ip_dependencies_available(dispatch.session());
        if unavailable && matches!(dispatch, Dispatch::Extension { .. }) {
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        }
        let slots = self.rate_limit_local_outcome_slots();
        let frame = if slots > 0 && !filters.is_empty() && phase != RequestIdPhase::Early {
            dispatch.session().begin_rate_limit_local_frame(slots)
        } else {
            None
        };
        let filters = if unavailable {
            self.ip_unavailable_gate
                .as_ref()
                .map(std::slice::from_ref)
                .unwrap_or(filters)
        } else {
            filters
        };
        let mut outcome = PluginRunningResult::GoodNext;
        for filter in filters {
            if !unavailable && phase != RequestIdPhase::Normal {
                let is_id = filter.name() == "RequestId";
                if (phase == RequestIdPhase::Early) != is_id {
                    continue;
                }
            }
            let session = dispatch.session();
            session.install_dye_plan(filter.dye_plan().cloned());
            // Strip declared request headers before any conditions or kill switch.
            session.strip_request_dye_once();
            let mut entry = Entry::start(filter.log_mode(), || {
                PluginLog::with_alias(filter.name(), filter.alias())
            });
            let result = filter.run_request(session, &mut entry.log).await;
            entry.finish();
            dispatch.push(entry, filters.len());
            if !matches!(result, PluginRunningResult::GoodNext | PluginRunningResult::Nothing) {
                outcome = result;
                break;
            }
        }
        if frame.is_some() {
            dispatch.session().end_rate_limit_local_frame(frame);
        }
        outcome
    }

    pub(in crate::plugins::runtime) fn run_sync_chain(&self, mut dispatch: Dispatch<'_, '_>) -> PluginRunningResult {
        if !self.ip_dependencies_available(dispatch.session()) {
            return dispatch.deny_response_ip();
        }
        for filter in &self.upstream_response_plugins {
            let session = dispatch.session();
            session.install_dye_plan(filter.dye_plan().cloned());
            let mut entry = Entry::start(filter.log_mode(), || {
                PluginLog::with_alias(filter.name(), filter.alias())
            });
            let result = filter.run_upstream_response_filter(session, &mut entry.log);
            if let Some(stop) = dispatch.finish_response(entry, result, self.upstream_response_plugins.len()) {
                return stop;
            }
        }
        // Route references prepare their slots above, before any direct body
        // filters appended to the same runtime. Match the body callback order.
        if self
            .upstream_response_body_plugins
            .iter()
            .any(|filter| filter.log_mode() == PluginLogMode::Timed)
        {
            match &mut dispatch {
                Dispatch::Stage { adapter, .. } => adapter.prepare_body_timings(self, None),
                Dispatch::Extension { session, token } => session.prepare_body_timings(self, Some(token)),
            }
        }
        PluginRunningResult::GoodNext
    }

    pub(in crate::plugins::runtime) async fn run_async_chain(
        &self,
        mut dispatch: Dispatch<'_, '_>,
    ) -> PluginRunningResult {
        if !self.ip_dependencies_available(dispatch.session()) {
            return dispatch.deny_response_ip();
        }
        for filter in &self.upstream_response_async_plugins {
            let session = dispatch.session();
            session.install_dye_plan(filter.dye_plan().cloned());
            let mut entry = Entry::start(filter.log_mode(), || {
                PluginLog::with_alias(filter.name(), filter.alias())
            });
            let result = filter.run_upstream_response(session, &mut entry.log).await;
            if let Some(stop) = dispatch.finish_response(entry, result, self.upstream_response_async_plugins.len()) {
                return stop;
            }
        }
        PluginRunningResult::GoodNext
    }

    pub(in crate::plugins::runtime) fn run_body_chain(
        &self,
        session: &mut dyn PluginSession,
        body: &Option<bytes::Bytes>,
        end_of_stream: bool,
    ) -> Option<Duration> {
        if !self.ip_dependencies_available(session) {
            session.mark_ip_body_denied();
            return None;
        }
        let mut max_delay = None;
        for (index, filter) in self.upstream_response_body_plugins.iter().enumerate() {
            session.install_dye_plan(filter.dye_plan().cloned());
            let start = (filter.log_mode() == PluginLogMode::Timed).then(Instant::now);
            let delay = filter.run_upstream_response_body_filter(body, end_of_stream, session);
            if let Some(start) = start {
                session.record_body_timing(
                    self.cache_identity(),
                    index,
                    Instant::now().saturating_duration_since(start),
                );
            }
            max_delay = max_delay.max(delay);
            if session.ctx().ip_body_denied() {
                break;
            }
        }
        max_delay
    }
}
