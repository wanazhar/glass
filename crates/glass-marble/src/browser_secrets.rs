//! Origin-bound browser secret fills from Marble's vault.
//!
//! The model may name a placeholder, but it never receives the bytes behind
//! it. This module checks the calling marble, credential expiry and exact
//! current origin before resolving through the ticketed vault broker. The
//! resolved value is passed only to the browser child for immediate local
//! substitution.

use crate::connectors::CredentialMetadata;
use crate::state::ProductState;
use crate::store::StateStore;
use crate::worker::now_millis;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Host-side access used by a workspace router. `validate` is the pre-approval
/// check; `resolve` performs the brokered fill immediately before execution.
#[doc(hidden)]
pub trait BrowserSecretAccess: Send + Sync {
    fn validate(&self, origin: &str, names: &[String]) -> Result<(), String>;
    fn resolve(&self, origin: &str, names: &[String]) -> Result<BTreeMap<String, String>, String>;
    fn has_origin_credential(&self, origin: &str) -> bool;
}

type MarbleIdentity = Arc<dyn Fn() -> String + Send + Sync>;

#[doc(hidden)]
pub struct BrowserSecretStore {
    state: Arc<Mutex<ProductState>>,
    store: Arc<StateStore>,
    marble_id: MarbleIdentity,
}

impl BrowserSecretStore {
    pub fn new(
        state: Arc<Mutex<ProductState>>,
        store: Arc<StateStore>,
        marble_id: impl Fn() -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            state,
            store,
            marble_id: Arc::new(marble_id),
        }
    }

    fn marble(&self) -> String {
        (self.marble_id)()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ProductState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn matching(
        &self,
        origin: &str,
        names: &[String],
    ) -> Result<Vec<(String, CredentialMetadata)>, String> {
        let marble = self.marble();
        let state = self.state();
        matching_in_state(&state, &marble, origin, names)
    }
}

fn matching_in_state(
    state: &ProductState,
    marble: &str,
    origin: &str,
    names: &[String],
) -> Result<Vec<(String, CredentialMetadata)>, String> {
    if names.is_empty() || names.len() > 16 {
        return Err("one browser fill resolves one to sixteen vault secrets".into());
    }
    let origin = crate::accounts::normalize_origin(origin)
        .map_err(|_| "the current browser page has no valid HTTPS origin".to_string())?;
    let now = now_millis();
    let mut resolved = Vec::with_capacity(names.len());
    for name in names {
        let matches = state
            .credentials
            .iter()
            .filter(|credential| browser_fill_usable(credential, marble, now))
            .filter(|credential| secret_alias(credential) == *name || credential.id == *name)
            .cloned()
            .collect::<Vec<_>>();
        let credential = match matches.as_slice() {
            [credential] => credential,
            [] => {
                return Err(format!(
                    "vault secret {name} is not available to this Marble"
                ));
            }
            _ => {
                return Err(format!(
                    "vault secret {name} is ambiguous; use its credential id"
                ));
            }
        };
        if !credential.origins.iter().any(|bound| bound == &origin) {
            return Err(format!("vault secret {name} is not bound to {origin}"));
        }
        resolved.push((name.clone(), credential.clone()));
    }
    Ok(resolved)
}

impl BrowserSecretAccess for BrowserSecretStore {
    fn validate(&self, origin: &str, names: &[String]) -> Result<(), String> {
        self.matching(origin, names).map(|_| ())
    }

    fn resolve(&self, origin: &str, names: &[String]) -> Result<BTreeMap<String, String>, String> {
        let matching = self.matching(origin, names)?;
        let broker = self
            .store
            .connector_broker()
            .ok_or_else(|| "the vault broker is unavailable".to_string())?;
        let mut ids = Vec::with_capacity(matching.len());
        let mut expiry = HashMap::new();
        for (_, credential) in &matching {
            ids.push(credential.id.clone());
            if let Some(expires) = credential.expires_at {
                expiry.insert(credential.id.clone(), expires);
            }
        }
        let resolved = crate::vault::brokered_credentials(&broker, &ids, expiry)?;
        let mut values = BTreeMap::new();
        for (name, credential) in &matching {
            let bytes = resolved
                .get(&credential.id)
                .ok_or_else(|| "the vault broker reply was incomplete".to_string())?;
            let value = String::from_utf8(bytes.clone())
                .map_err(|_| format!("vault secret {name} is not valid UTF-8 text"))?;
            values.insert(name.clone(), value);
        }
        let ids = matching
            .iter()
            .map(|(_, credential)| credential.id.clone())
            .collect::<Vec<_>>();
        let mut state = self.state();
        let now = now_millis();
        let mut changed = false;
        for credential in state.credentials.iter_mut() {
            if ids.iter().any(|id| id == &credential.id) {
                credential.last_used_at = Some(now);
                credential.updated_at = now;
                changed = true;
            }
        }
        if changed {
            state.bump();
        }
        drop(state);
        if changed {
            let snapshot = self.state().clone();
            crate::store::persist(&self.store, &snapshot);
        }
        Ok(values)
    }

    fn has_origin_credential(&self, origin: &str) -> bool {
        let Ok(origin) = crate::accounts::normalize_origin(origin) else {
            return false;
        };
        let marble = self.marble();
        let now = now_millis();
        self.state().credentials.iter().any(|credential| {
            browser_fill_usable(credential, &marble, now)
                && credential.origins.iter().any(|bound| bound == &origin)
        })
    }
}

pub(crate) fn has_browser_fill_credential(
    state: &ProductState,
    marble: &str,
    origin: &str,
) -> bool {
    let Ok(origin) = crate::accounts::normalize_origin(origin) else {
        return false;
    };
    let now = now_millis();
    state.credentials.iter().any(|credential| {
        browser_fill_usable(credential, marble, now)
            && credential.origins.iter().any(|bound| bound == &origin)
    })
}

fn browser_fill_usable(credential: &CredentialMetadata, marble: &str, now: u64) -> bool {
    matches!(credential.kind.as_str(), "password" | "token")
        && credential
            .owner_marble_id
            .as_deref()
            .is_none_or(|owner| owner == marble)
        && credential.expires_at.is_none_or(|expires| expires > now)
        && !credential.origins.is_empty()
}

/// Stable placeholder alias for one credential. Labels become lowercase
/// dot-separated words (`GitHub password` → `github.password`); if a label has
/// no usable letters or digits, the credential id remains the only name.
pub(crate) fn secret_alias(credential: &CredentialMetadata) -> String {
    let mut alias = String::new();
    let mut separator = false;
    for character in credential.label.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if separator && !alias.is_empty() && !alias.ends_with('.') {
                alias.push('.');
            }
            separator = false;
            alias.push(character);
        } else {
            separator = true;
        }
        if alias.len() >= crate::secret_placeholder::MAX_NAME_BYTES {
            break;
        }
    }
    while alias.ends_with('.') {
        alias.pop();
    }
    if alias.is_empty() {
        credential.id.to_ascii_lowercase()
    } else {
        alias
    }
}

/// Placeholder aliases that are usable and unambiguous for one marble. Values
/// are never part of this list; it exists so the tool manual can name exactly
/// what the model may write.
pub(crate) fn available_secret_names(state: &ProductState, marble: &str) -> Vec<String> {
    let now = now_millis();
    let mut aliases: BTreeMap<String, usize> = BTreeMap::new();
    for credential in state
        .credentials
        .iter()
        .filter(|credential| browser_fill_usable(credential, marble, now))
    {
        *aliases.entry(secret_alias(credential)).or_default() += 1;
    }
    aliases
        .into_iter()
        .filter_map(|(alias, count)| (count == 1).then_some(alias))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(label: &str) -> CredentialMetadata {
        CredentialMetadata {
            id: "credential-test".into(),
            label: label.into(),
            kind: "password".into(),
            owner_marble_id: None,
            connector_id: None,
            created_at: 0,
            updated_at: 0,
            last_used_at: None,
            expires_at: None,
            origins: vec!["https://github.com".into()],
            secret_ref: "marble-vault://credentials/credential-test".into(),
        }
    }

    #[test]
    fn credential_aliases_are_lowercase_dot_separated_and_bounded() {
        assert_eq!(
            secret_alias(&credential("GitHub password")),
            "github.password"
        );
        assert_eq!(
            secret_alias(&credential("  Shop / Checkout CVC  ")),
            "shop.checkout.cvc"
        );
        assert_eq!(secret_alias(&credential("!!!")), "credential-test");
    }

    #[test]
    fn matching_requires_the_exact_bound_origin_and_usable_credential() {
        let mut state = ProductState::default();
        state.credentials.push(credential("GitHub password"));
        let names = vec!["github.password".to_owned(), "credential-test".to_owned()];
        assert!(
            matching_in_state(&state, "marble", "https://github.com", &names)
                .unwrap()
                .iter()
                .any(|(name, _)| name == "github.password")
        );
        assert!(
            matching_in_state(&state, "marble", "https://github.com", &names)
                .unwrap()
                .iter()
                .any(|(name, _)| name == "credential-test"),
            "the exact credential id is also a valid handle"
        );
        let wrong_origin =
            matching_in_state(&state, "marble", "https://evil.example", &names).unwrap_err();
        assert!(wrong_origin.contains("not bound"), "{wrong_origin}");
        let subdomain =
            matching_in_state(&state, "marble", "https://login.github.com", &names).unwrap_err();
        assert!(subdomain.contains("not bound"), "{subdomain}");

        state.credentials[0].owner_marble_id = Some("owner".into());
        let wrong_owner =
            matching_in_state(&state, "marble", "https://github.com", &names).unwrap_err();
        assert!(wrong_owner.contains("not available"), "{wrong_owner}");
        state.credentials[0].owner_marble_id = None;
        state.credentials[0].expires_at = Some(1);
        let expired =
            matching_in_state(&state, "marble", "https://github.com", &names).unwrap_err();
        assert!(expired.contains("not available"), "{expired}");
    }

    #[test]
    fn origin_credential_probe_requires_a_bound_unexpired_secret_record() {
        let mut state = ProductState::default();
        assert!(!has_browser_fill_credential(
            &state,
            "marble",
            "https://github.com"
        ));
        state.credentials.push(credential("GitHub password"));
        assert!(has_browser_fill_credential(
            &state,
            "marble",
            "https://github.com"
        ));
        assert!(!has_browser_fill_credential(
            &state,
            "marble",
            "https://evil.example"
        ));
        state.credentials[0].origins.clear();
        assert!(!has_browser_fill_credential(
            &state,
            "marble",
            "https://github.com"
        ));
    }

    #[test]
    fn available_names_hide_ambiguous_aliases_without_values() {
        let mut state = ProductState::default();
        let mut first = credential("GitHub password");
        first.id = "credential-one".into();
        let mut second = credential("github password");
        second.id = "credential-two".into();
        state.credentials.push(first);
        state.credentials.push(second);
        assert!(available_secret_names(&state, "marble").is_empty());
        state.credentials[1].label = "Shop card".into();
        assert_eq!(
            available_secret_names(&state, "marble"),
            ["github.password".to_owned(), "shop.card".to_owned()]
        );
    }
}
