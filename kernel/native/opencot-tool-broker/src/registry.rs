// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

use crate::{definition::ToolDefinition, error::ToolError};
use opencot_protocol::{PluginGeneration, PluginId};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Arc<RwLock<HashMap<String, ToolDefinition>>>,
}

impl ToolRegistry {
    pub fn register(&self, definition: ToolDefinition) -> Result<(), ToolError> {
        self.register_batch(vec![definition])
    }

    pub fn register_batch(&self, definitions: Vec<ToolDefinition>) -> Result<(), ToolError> {
        validate_batch(&definitions)?;
        let mut tools = self.tools.write().unwrap();
        let mut candidate = tools.clone();
        for definition in definitions {
            insert_definition(&mut candidate, definition)?;
        }
        *tools = candidate;
        Ok(())
    }

    pub fn unregister(&self, name: &str) -> Option<ToolDefinition> {
        self.tools.write().unwrap().remove(name)
    }

    pub fn get(&self, name: &str) -> Option<ToolDefinition> {
        self.tools.read().unwrap().get(name).cloned()
    }

    pub fn list(&self) -> Vec<ToolDefinition> {
        self.tools.read().unwrap().values().cloned().collect()
    }

    fn remove_plugin(
        &self,
        plugin_id: &PluginId,
        generation: PluginGeneration,
    ) -> Vec<ToolDefinition> {
        let mut tools = self.tools.write().unwrap();
        let names = tools
            .iter()
            .filter(|(_, definition)| {
                definition.plugin_id.as_ref() == Some(plugin_id)
                    && definition.generation == Some(generation)
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        names
            .into_iter()
            .filter_map(|name| tools.remove(&name))
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
struct GenerationState {
    generation: PluginGeneration,
    active: bool,
}

#[derive(Clone, Default)]
pub struct PluginRegistry {
    generations: Arc<RwLock<HashMap<PluginId, GenerationState>>>,
    tools: ToolRegistry,
}

impl PluginRegistry {
    pub fn register_definition(&self, definition: ToolDefinition) -> Result<(), ToolError> {
        validate_definition(&definition)?;
        let id = definition.plugin_id.clone().ok_or_else(|| {
            ToolError::InvalidArguments("plugin definition requires a plugin id".into())
        })?;
        let generation = definition.generation.ok_or_else(|| {
            ToolError::InvalidArguments("plugin definition requires a generation".into())
        })?;
        let mut generations = self.generations.write().unwrap();
        if let Some(state) = generations.get(&id).copied() {
            if generation < state.generation {
                return Err(ToolError::PluginGenerationStale {
                    plugin_id: id,
                    expected: state.generation,
                    actual: generation,
                });
            }
            if !state.active && generation == state.generation {
                return Err(ToolError::PluginGenerationStopped {
                    plugin_id: id,
                    generation,
                });
            }
        }
        self.tools.register(definition)?;
        generations.insert(
            id,
            GenerationState {
                generation,
                active: true,
            },
        );
        Ok(())
    }

    pub fn register(
        &self,
        id: PluginId,
        generation: PluginGeneration,
        definitions: Vec<ToolDefinition>,
    ) -> Result<(), ToolError> {
        self.register_with_commit(id, generation, definitions, || Ok(()))
    }

    /// Validate a replacement before committing external state, then publish it.
    /// The callback runs with generation/tool write locks held and must not call
    /// back into the broker. Any lock acquired by the callback must be ordered
    /// after broker locks; callers must not enter the broker holding that lock.
    /// A callback error leaves both the original batch and generation untouched.
    pub fn register_with_commit<E: From<ToolError>>(
        &self,
        id: PluginId,
        generation: PluginGeneration,
        definitions: Vec<ToolDefinition>,
        commit: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        validate_plugin_batch(&id, generation, &definitions)?;
        let mut generations = self.generations.write().unwrap();
        if let Some(state) = generations.get(&id).copied() {
            if generation < state.generation {
                return Err(ToolError::PluginGenerationStale {
                    plugin_id: id,
                    expected: state.generation,
                    actual: generation,
                }
                .into());
            }
            if !state.active && generation == state.generation {
                return Err(ToolError::PluginGenerationStopped {
                    plugin_id: id,
                    generation,
                }
                .into());
            }
        }

        let mut tools = self.tools.tools.write().unwrap();
        let mut candidate = tools.clone();
        candidate.retain(|_, definition| definition.plugin_id.as_ref() != Some(&id));
        for definition in definitions {
            if candidate.contains_key(&definition.name) {
                return Err(ToolError::DuplicateTool(definition.name).into());
            }
            candidate.insert(
                definition.name.clone(),
                definition.with_plugin(id.clone(), generation),
            );
        }
        commit()?;
        *tools = candidate;
        generations.insert(
            id,
            GenerationState {
                generation,
                active: true,
            },
        );
        Ok(())
    }

    pub fn unregister(
        &self,
        id: &PluginId,
        generation: PluginGeneration,
    ) -> Result<Vec<ToolDefinition>, ToolError> {
        let mut generations = self.generations.write().unwrap();
        let state = generations
            .get_mut(id)
            .ok_or_else(|| ToolError::PluginGenerationUnknown {
                plugin_id: id.clone(),
                actual: generation,
            })?;
        if generation != state.generation {
            return Err(ToolError::PluginGenerationStale {
                plugin_id: id.clone(),
                expected: state.generation,
                actual: generation,
            });
        }
        if !state.active {
            return Err(ToolError::PluginGenerationStopped {
                plugin_id: id.clone(),
                generation,
            });
        }
        let removed = self.tools.remove_plugin(id, generation);
        state.active = false;
        Ok(removed)
    }

    pub fn check_generation(
        &self,
        id: &PluginId,
        actual: PluginGeneration,
    ) -> Result<(), ToolError> {
        let state = self
            .generations
            .read()
            .unwrap()
            .get(id)
            .copied()
            .ok_or_else(|| ToolError::PluginGenerationUnknown {
                plugin_id: id.clone(),
                actual,
            })?;
        if state.generation != actual {
            return Err(ToolError::PluginGenerationStale {
                plugin_id: id.clone(),
                expected: state.generation,
                actual,
            });
        }
        if !state.active {
            return Err(ToolError::PluginGenerationStopped {
                plugin_id: id.clone(),
                generation: actual,
            });
        }
        Ok(())
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    pub fn registry(&self) -> ToolRegistry {
        self.tools.clone()
    }
}

fn validate_batch(definitions: &[ToolDefinition]) -> Result<(), ToolError> {
    let mut names = std::collections::HashSet::new();
    for definition in definitions {
        validate_definition(definition)?;
        if !names.insert(definition.name.clone()) {
            return Err(ToolError::DuplicateTool(definition.name.clone()));
        }
    }
    Ok(())
}

fn validate_plugin_batch(
    plugin_id: &PluginId,
    generation: PluginGeneration,
    definitions: &[ToolDefinition],
) -> Result<(), ToolError> {
    validate_batch(definitions)?;
    for definition in definitions {
        if let Some(definition_plugin) = &definition.plugin_id {
            if definition_plugin != plugin_id {
                return Err(ToolError::InvalidArguments(format!(
                    "definition {} belongs to a different plugin",
                    definition.name
                )));
            }
        }
        if let Some(definition_generation) = definition.generation {
            if definition_generation != generation {
                return Err(ToolError::InvalidArguments(format!(
                    "definition {} belongs to a different generation",
                    definition.name
                )));
            }
        }
    }
    Ok(())
}

fn validate_definition(definition: &ToolDefinition) -> Result<(), ToolError> {
    match (&definition.plugin_id, definition.generation) {
        (Some(_), None) | (None, Some(_)) => Err(ToolError::InvalidArguments(format!(
            "plugin definition {} must include both plugin id and generation",
            definition.name
        ))),
        _ => Ok(()),
    }
}

fn insert_definition(
    tools: &mut HashMap<String, ToolDefinition>,
    definition: ToolDefinition,
) -> Result<(), ToolError> {
    if let Some(existing) = tools.get(&definition.name) {
        match (
            existing.plugin_id.as_ref(),
            existing.generation,
            definition.plugin_id.as_ref(),
            definition.generation,
        ) {
            (Some(existing_plugin), Some(old), Some(new_plugin), Some(new))
                if existing_plugin == new_plugin && new > old => {}
            _ => return Err(ToolError::DuplicateTool(definition.name)),
        }
    }
    tools.insert(definition.name.clone(), definition);
    Ok(())
}
