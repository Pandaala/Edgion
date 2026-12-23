//! Selection of the executable source behind a class-scoped plugin reference.

use super::{Arc, CompiledPlugins, EntryDemand, HashMap, PluginGeneration};

#[derive(Clone)]
pub(super) struct Selection {
    pub(super) raw_key: String,
    pub(super) latest: u64,
    pub(super) executable: u64,
    pub(super) permitted: EntryDemand,
    activatable: bool,
}

impl Selection {
    pub(super) fn resolve(
        generations: &mut HashMap<u64, PluginGeneration>,
        class: &str,
        raw_key: &str,
        latest: u64,
        prior: Option<&Self>,
        paths: &super::PathNormalizationConfig,
    ) -> (Arc<CompiledPlugins>, Self) {
        let generation = generations.get_mut(&latest).expect("latest source owns its generation");
        let incoming = generation.compile_for_class_with_paths(class, &[], paths);
        let retained = prior
            .filter(|prior| {
                !incoming.is_activatable
                    && incoming.retain_previous_on_invalid_update
                    && prior.activatable
                    && prior.executable != latest
            })
            .and_then(|prior| {
                let actions = generations[&latest].actions(class).to_vec();
                let candidate = generations.get_mut(&prior.executable)?;
                // A policy relaxation cannot resurrect a previously excluded
                // slot while the current generation is invalid.
                if !candidate.permitted(class).is_subset(&prior.permitted) {
                    return None;
                }
                let view = candidate.compile_for_class_with_paths(class, &actions, paths);
                (view.is_activatable && incoming.can_retain_previous(&view)).then_some((prior.executable, view))
            });
        let (executable, view) = retained.unwrap_or((latest, incoming));
        let selection = Self {
            raw_key: raw_key.to_owned(),
            latest,
            executable,
            permitted: generations[&executable].permitted(class).clone(),
            activatable: view.is_activatable,
        };
        (view, selection)
    }
}
