use super::{hash_token, DeviceRecord, DeviceRegistry, DeviceScope, RegistryMutationError};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AlertEnvironment {
    Sandbox,
    Production,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PushRegistration {
    pub token: String,
    pub environment: AlertEnvironment,
}

// APNs tokens are addresses. Keep them out of diagnostics as well as DeviceView.
impl fmt::Debug for PushRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushRegistration")
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct MediaAlerts {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    origins: Vec<String>,
    registration: Option<PushRegistration>,
    pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_session: Option<String>,
}

impl MediaAlerts {
    pub(super) fn is_empty(&self) -> bool {
        self.origins.is_empty() && self.registration.is_none() && self.pending.is_none()
    }
}

pub(crate) struct PendingAlert {
    pub device_id: String,
    pub registration: PushRegistration,
    pub generation: String,
}

impl DeviceRecord {
    fn can_receive_for(&self, origin: &str) -> bool {
        !self.revoked
            && self.scope == DeviceScope::Full
            && self.media_alerts.registration.is_some()
            && self.media_alerts.origins.iter().any(|id| id == origin)
    }
}

impl DeviceRegistry {
    fn update_alerts(
        &self,
        change: impl FnOnce(&mut [DeviceRecord]) -> bool,
    ) -> Result<(), RegistryMutationError> {
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        if change(&mut candidate) {
            self.persist(&candidate)?;
            *devices = candidate;
        }
        Ok(())
    }

    /// Only the paired phone that originated a private session receives its alerts.
    pub(crate) fn bind_media_origin(
        &self,
        device_id: &str,
        session_id: &str,
    ) -> Result<(), RegistryMutationError> {
        let origin = hash_token(session_id);
        self.update_alerts(|records| {
            if records
                .iter()
                .any(|d| d.media_alerts.origins.contains(&origin))
            {
                return false;
            }
            let Some(d) = records
                .iter_mut()
                .find(|d| d.id == device_id && d.scope == DeviceScope::Full && !d.revoked)
            else {
                return false;
            };
            d.media_alerts.origins.push(origin);
            true
        })
    }

    pub(crate) fn set_push_registration(
        &self,
        id: &str,
        registration: Option<PushRegistration>,
    ) -> Result<bool, RegistryMutationError> {
        let mut authorized = false;
        self.update_alerts(|records| {
            let Some(index) = records
                .iter()
                .position(|d| d.id == id && d.scope == DeviceScope::Full && !d.revoked)
            else {
                return false;
            };
            authorized = true;
            let mut changed = false;
            // After a reinstall/re-pair, the same address may have a new device principal.
            for (i, d) in records.iter_mut().enumerate() {
                if i != index
                    && registration.is_some()
                    && d.media_alerts.registration == registration
                {
                    d.media_alerts.registration = None;
                    d.media_alerts.pending = None;
                    d.media_alerts.latest_session = None;
                    changed = true;
                }
            }
            let alerts = &mut records[index].media_alerts;
            if alerts.registration != registration {
                if registration.is_none() {
                    alerts.pending = None;
                    alerts.latest_session = None;
                }
                alerts.registration = registration;
                changed = true;
            }
            changed
        })?;
        Ok(authorized)
    }

    pub(crate) fn has_media_recipient(&self, session_id: &str) -> bool {
        let origin = hash_token(session_id);
        self.devices
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.can_receive_for(&origin))
    }

    pub(crate) fn queue_media_alert(
        &self,
        session_id: &str,
        generation: &str,
    ) -> Result<(), RegistryMutationError> {
        let origin = hash_token(session_id);
        self.update_alerts(|records| {
            let Some(device) = records.iter_mut().find(|d| d.can_receive_for(&origin)) else {
                return false;
            };
            if device.media_alerts.pending.as_deref() == Some(generation) {
                return false;
            }
            device.media_alerts.pending = Some(generation.to_owned());
            device.media_alerts.latest_session = Some(session_id.to_owned());
            true
        })
    }

    pub(crate) fn latest_alert_session(&self, device_id: &str) -> Option<String> {
        let devices = self.devices.lock().unwrap();
        let device = devices.iter().find(|d| {
            d.id == device_id
                && d.scope == DeviceScope::Full
                && !d.revoked
                && d.media_alerts.registration.is_some()
        })?;
        device.media_alerts.latest_session.clone()
    }

    pub(crate) fn pending_alerts(&self) -> Vec<PendingAlert> {
        self.devices
            .lock()
            .unwrap()
            .iter()
            .filter(|d| !d.revoked && d.scope == DeviceScope::Full)
            .filter_map(|d| {
                Some(PendingAlert {
                    device_id: d.id.clone(),
                    registration: d.media_alerts.registration.clone()?,
                    generation: d.media_alerts.pending.clone()?,
                })
            })
            .collect()
    }

    pub(crate) fn finish_alert(
        &self,
        sent: &PendingAlert,
        retire_token: bool,
    ) -> Result<(), RegistryMutationError> {
        self.update_alerts(|records| {
            let Some(d) = records.iter_mut().find(|d| d.id == sent.device_id) else {
                return false;
            };
            let a = &mut d.media_alerts;
            if a.pending.as_ref() != Some(&sent.generation)
                || a.registration.as_ref() != Some(&sent.registration)
            {
                return false;
            }
            a.pending = None;
            if retire_token {
                a.registration = None;
                a.latest_session = None;
            }
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_origin_receives_alerts_and_stale_completions_cannot_clear_new_delivery() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("registry");
        let registry = DeviceRegistry::load(path.clone());
        let (_, a) = registry.pair("A").unwrap();
        let (_, b) = registry.pair("B").unwrap();
        let registration = |token: &str| {
            Some(PushRegistration {
                token: token.to_owned(),
                environment: AlertEnvironment::Sandbox,
            })
        };
        registry
            .set_push_registration(&a.id, registration("aaaa"))
            .unwrap();
        registry
            .set_push_registration(&b.id, registration("bbbb"))
            .unwrap();
        registry.bind_media_origin(&a.id, "session").unwrap();
        registry.bind_media_origin(&b.id, "session").unwrap();
        registry.queue_media_alert("session", "1").unwrap();
        let registry = DeviceRegistry::load(path);
        let pending = registry.pending_alerts();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].device_id, a.id);
        assert_eq!(
            registry.latest_alert_session(&a.id).as_deref(),
            Some("session")
        );
        assert!(registry.latest_alert_session(&b.id).is_none());
        registry.queue_media_alert("session", "2").unwrap();
        registry.finish_alert(&pending[0], true).unwrap();
        assert_ne!(
            registry.pending_alerts()[0].generation,
            pending[0].generation
        );
        let before_rotation = registry.pending_alerts().pop().unwrap();
        registry
            .set_push_registration(&a.id, registration("cccc"))
            .unwrap();
        registry.finish_alert(&before_rotation, true).unwrap();
        let after_rotation = registry.pending_alerts().pop().unwrap();
        assert_eq!(after_rotation.registration.token, "cccc");
        assert_eq!(before_rotation.generation, after_rotation.generation);
        registry.revoke(&a.id).unwrap();
        assert!(registry.pending_alerts().is_empty());
        registry.queue_media_alert("session", "3").unwrap();
        assert!(registry.pending_alerts().is_empty());
        assert!(!serde_json::to_string(&registry.list())
            .unwrap()
            .contains("bbbb"));
    }
}
