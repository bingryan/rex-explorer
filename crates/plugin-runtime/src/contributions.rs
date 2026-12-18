use std::collections::HashMap;

use rex_explorer_plugin_api::contribution::{Contribution, ContributionType};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
    DuplicateId {
        contribution_id: String,
        existing_owner: String,
    },
    Invalid {
        contribution_id: String,
        reason: String,
    },
}

#[derive(Debug, Default)]
pub struct ContributionRegistry {
    entries: HashMap<String, (String, Contribution)>,
}

impl ContributionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates each contribution (id rules via contribution::validate) and enforces
    /// globally unique id. All-or-nothing per call.
    pub fn register(
        &mut self,
        plugin_id: &str,
        contributions: Vec<Contribution>,
    ) -> Result<Vec<String>, RegisterError> {
        let mut temp = self.entries.clone();
        let ids = apply(&mut temp, plugin_id, contributions)?;
        self.entries = temp;
        Ok(ids)
    }

    /// Replaces all contributions owned by plugin_id atomically; returns new registered ids.
    pub fn replace_owner(
        &mut self,
        plugin_id: &str,
        contributions: Vec<Contribution>,
    ) -> Result<Vec<String>, RegisterError> {
        let mut temp = self.entries.clone();
        temp.retain(|_, (owner, _)| owner != plugin_id);
        let ids = apply(&mut temp, plugin_id, contributions)?;
        self.entries = temp;
        Ok(ids)
    }

    /// Only removes ids owned by plugin_id; returns number removed.
    pub fn unregister(&mut self, plugin_id: &str, ids: &[String]) -> usize {
        let mut removed = 0;
        for id in ids {
            let owned = self
                .entries
                .get(id)
                .is_some_and(|(owner, _)| owner == plugin_id);
            if owned {
                self.entries.remove(id);
                removed += 1;
            }
        }
        removed
    }

    pub fn remove_owner(&mut self, plugin_id: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, (owner, _)| owner != plugin_id);
        before - self.entries.len()
    }

    /// Sorted by priority asc, then contribution id asc.
    pub fn resolve(
        &self,
        kind: ContributionType,
        page: &str,
        region: Option<&str>,
    ) -> Vec<(String, Contribution)> {
        let mut out: Vec<(String, Contribution)> = self
            .entries
            .values()
            .filter(|(_, c)| {
                if c.kind != kind {
                    return false;
                }
                let Some(placement) = c.placement.as_ref() else {
                    return false;
                };
                if placement.page.as_deref() != Some(page) {
                    return false;
                }
                match region {
                    None => true,
                    Some(r) => match placement.region.as_deref() {
                        None => true,
                        Some(pr) => pr == r,
                    },
                }
            })
            .map(|(owner, c)| (owner.clone(), c.clone()))
            .collect();
        out.sort_by(|(_, a), (_, b)| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Sorted by priority asc, then contribution id asc.
    pub fn all(&self) -> Vec<(String, Contribution)> {
        let mut out: Vec<(String, Contribution)> = self
            .entries
            .values()
            .map(|(owner, c)| (owner.clone(), c.clone()))
            .collect();
        out.sort_by(|(_, a), (_, b)| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        out
    }

    pub fn get(&self, contribution_id: &str) -> Option<(String, Contribution)> {
        self.entries
            .get(contribution_id)
            .map(|(owner, c)| (owner.clone(), c.clone()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn apply(
    entries: &mut HashMap<String, (String, Contribution)>,
    plugin_id: &str,
    contributions: Vec<Contribution>,
) -> Result<Vec<String>, RegisterError> {
    let mut ids = Vec::with_capacity(contributions.len());
    for contribution in contributions {
        contribution
            .validate()
            .map_err(|e| RegisterError::Invalid {
                contribution_id: contribution.id.clone(),
                reason: e.to_string(),
            })?;
        if let Some((existing_owner, _)) = entries.get(&contribution.id)
            && existing_owner != plugin_id
        {
            return Err(RegisterError::DuplicateId {
                contribution_id: contribution.id.clone(),
                existing_owner: existing_owner.clone(),
            });
        }
        ids.push(contribution.id.clone());
        entries.insert(
            contribution.id.clone(),
            (plugin_id.to_string(), contribution),
        );
    }
    Ok(ids)
}
