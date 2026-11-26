use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    AlwaysAllow,
    AllowOnce,
    Cancel,
    DenyOnce,
    AlwaysDeny,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, ToSchema)]
pub enum PrincipalType {
    Extension,
    Tool,
}

/// Which channel an answer to an approval prompt arrived on. Today every
/// caller passes `Bearer` (the daemon's shared API credential, which an agent
/// with a shell can also reach) and nothing is enforced yet; the owner channel
/// will pass `Owner` and enforcement will switch on in this one place. Until
/// then an approval prompt guards against model mistakes and ordinary
/// injection, not against an agent using its shell to answer its own prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationProvenance {
    Bearer,
    Owner,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct PermissionConfirmation {
    pub principal_type: PrincipalType,
    pub permission: Permission,
}
