//! Machine-node wire types and security primitives shared by NyxID and its node.

pub mod authority;
pub mod binary;
pub mod config;
pub mod context;
pub mod desktop;
pub mod gateway;
pub mod signing;
pub mod text;
pub mod update;

use serde::{Deserialize, Serialize};

pub const CUA_TOOLS: &str = include_str!("../resources/cua-tools.json");

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_RESULT_BYTES: usize = 9_000;
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_FRAME_BYTES: usize = 5 * 1024 * 1024;
/// Encrypted user uploads and their signed transfer to a machine share this cap.
/// Owner tool images and clipboard transfers retain their separate 5 MiB limit.
pub const MAX_ATTACHMENT_UPLOAD_BYTES: usize = 20 * 1024 * 1024;
pub mod handoff;
/// Git receive-pack sends the pack before receiving response headers. The
/// command's own lifetime and stream idle limits still bound this allowance.
pub const GIT_UPLOAD_TIMEOUT_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confirmation {
    #[default]
    None,
    Changes,
    All,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComputerMode {
    #[default]
    Standard,
    Unrestricted,
}

pub const SECURE_BROWSER_SCREENSHOT_GUIDANCE: &str = concat!(
    "Secure browser screenshots are not saved as attachments because the page can show passwords and private account data. ",
    "For a page that needs no sign-in, use nyx__machine_browser on the same machine with browser=dev, action=navigate and the page URL. ",
    "Then use browser=dev and action=screenshot with the returned snapshot.tab_id. The developer browser has a separate profile and no saved logins. ",
    "If Computer is enabled and granted, use nyx__machine_computer with an advertised tool."
);

pub fn is_secure_browser_screenshot(parameters: &serde_json::Value) -> bool {
    parameters["action"] == "screenshot"
        && parameters["browser"].as_str().unwrap_or("secure") == "secure"
}

pub const BROWSER_POLICY_MISMATCH_REASON: &str = "browser_policy_extension_mismatch";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct BrowserPolicyMismatch {
    pub reason: String,
    pub setup_command: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ComputerPermissions {
    pub screen_recording: Option<bool>,
    pub accessibility: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MachineProfile {
    pub version: u32,
    /// Changes on daemon restart, remains stable across WebSocket reconnects.
    pub runtime_id: String,
    pub shell: bool,
    pub files: bool,
    pub computer: bool,
    pub browser: Option<bool>,
    pub authority_versions: Vec<u32>,
    /// Conservative signed-timestamp lease timing; absent means ACK-only recovery.
    pub authority_timing_v1: bool,
    /// Exact turn/job cancellation; absent on older nodes.
    pub exact_cancel: bool,
    /// Queued owner desktop input with fast insertion of unmapped text.
    #[serde(default)]
    pub owner_paste_chunks: bool,
    /// Echoes desktop takeover IDs and the acknowledged controller revision.
    #[serde(default)]
    pub takeover_correlation: bool,
    #[serde(default)]
    pub guest_handoff_v1: bool,
    /// Absent on old nodes; never inferred from protocol v2 alone.
    pub separated: Option<context::Support>,
    /// Live mechanism evidence for new setup selection; absent on older nodes.
    pub separation_evidence: Option<context::Evidence>,
    /// Recorded setup intent for new assignments; absent on older profiles.
    pub separation_choice: Option<context::Choice>,
    pub os: String,
    pub arch: String,
    pub roots: Vec<String>,
    pub computer_mode: ComputerMode,
    pub cua_version: Option<String>,
    pub computer_tools: Vec<String>,
    pub computer_ready: bool,
    pub computer_permissions: Option<ComputerPermissions>,
    pub browser_isolated: bool,
    /// None on nodes predating the actual agent-UID filesystem access probe.
    pub commands_isolated: Option<bool>,
    pub saved_login_ready: bool,
    /// Browser action protocol support, independent of transient readiness.
    pub browser_tools: bool,
    /// Set when installed managed browser policies or native-host manifest name a
    /// different extension ID than this binary's pinned extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_policy_mismatch: Option<BrowserPolicyMismatch>,
    pub installation: Option<update::Installation>,
    pub updater_ready: bool,
    pub updater: Option<update::CompanionStatus>,
}

impl MachineProfile {
    pub fn browser_enabled(&self) -> bool {
        self.browser.unwrap_or(self.computer)
    }
    pub fn authority_v2(&self) -> bool {
        self.authority_versions.contains(&authority::VERSION)
    }
    pub fn authority_v3(&self) -> bool {
        self.authority_versions
            .contains(&authority::EXTERNAL_VERSION)
    }
    pub fn enabled(&self) -> bool {
        self.version == PROTOCOL_VERSION
            && (self.shell || self.files || self.computer || self.browser_enabled())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    AuthorityRenew,
    AuthorityRevoke,
    ProxyUpload,
    ServiceCall,
    JobFinished,
    Exec,
    Job,
    JobCancel,
    ListFiles,
    ReadFile,
    WriteFile,
    EditFile,
    SaveAttachment,
    GuestHandoff,
    ShareFile,
    Computer,
    Browser,
    Cancel,
    CancelExact,
    Upgrade,
    UpgradeStatus,
    ContainerInspect,
    ContainerMigrate,
    DesktopOpen,
    DesktopClose,
    DesktopControl,
    DesktopInput,
    FillLogin,
}

impl Operation {
    pub fn allowed(self, profile: &MachineProfile) -> bool {
        if profile.version != PROTOCOL_VERSION {
            return false;
        }
        match self {
            Self::ProxyUpload => false,
            Self::GuestHandoff => profile.files && profile.guest_handoff_v1,
            Self::AuthorityRenew | Self::AuthorityRevoke => profile.authority_v2(),
            Self::CancelExact => profile.enabled() && profile.exact_cancel,
            Self::Cancel | Self::Upgrade | Self::UpgradeStatus => profile.enabled(),
            Self::ContainerInspect
            | Self::ContainerMigrate
            | Self::Exec
            | Self::Job
            | Self::JobCancel
            | Self::ServiceCall
            | Self::JobFinished => profile.shell,
            Self::ListFiles
            | Self::ReadFile
            | Self::WriteFile
            | Self::EditFile
            | Self::SaveAttachment
            | Self::ShareFile => profile.files,
            Self::Browser | Self::FillLogin => profile.browser_enabled(),
            Self::Computer => profile.computer && profile.browser_enabled(),
            Self::DesktopOpen | Self::DesktopClose | Self::DesktopControl | Self::DesktopInput => {
                profile.computer || profile.browser_enabled()
            }
        }
    }
}

/// Parameters may contain a login value, commands, or paths; Debug never does.
#[derive(Clone, Deserialize, Serialize)]
pub struct Request<P = serde_json::Value> {
    #[serde(default = "legacy_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<Box<authority::Authority>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_authority: Option<Box<authority::ExternalAuthority>>,
    pub request_id: String,
    pub node_id: String,
    pub operation: Operation,
    pub parameters: P,
    pub timestamp: i64,
    pub nonce: String,
    pub signature: String,
}

fn legacy_version() -> u32 {
    1
}

impl Request {
    pub fn with_parameters_owner<P: From<serde_json::Value>>(self) -> Request<P> {
        Request {
            parameters: self.parameters.into(),
            version: self.version,
            authority: self.authority,
            external_authority: self.external_authority,
            request_id: self.request_id,
            node_id: self.node_id,
            operation: self.operation,
            timestamp: self.timestamp,
            nonce: self.nonce,
            signature: self.signature,
        }
    }
}
impl<P> std::fmt::Debug for Request<P> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MachineRequest")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Failure {
    pub code: u32,
    pub message: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Response {
    pub request_id: String,
    pub result: serde_json::Value,
}
impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MachineResponse { [REDACTED] }")
    }
}

#[cfg(test)]
mod exact_cancel_tests {
    use super::*;
    #[test]
    fn exact_cancel_is_explicit_and_preserves_old_operation_permissions() {
        let mut old: MachineProfile =
            serde_json::from_value(serde_json::json!({"version": PROTOCOL_VERSION, "shell": true}))
                .unwrap();
        assert!(!old.exact_cancel);
        assert!(!Operation::CancelExact.allowed(&old));
        for operation in [
            Operation::Cancel,
            Operation::Exec,
            Operation::Job,
            Operation::JobCancel,
        ] {
            assert!(operation.allowed(&old));
        }
        old.exact_cancel = true;
        assert!(Operation::CancelExact.allowed(&old));
        assert_eq!(
            serde_json::to_value(Operation::CancelExact).unwrap(),
            "cancel_exact"
        );
        assert_eq!(serde_json::to_value(Operation::Cancel).unwrap(), "cancel");
    }

    #[test]
    fn owner_paste_chunks_requires_explicit_support() {
        let old: MachineProfile =
            serde_json::from_value(serde_json::json!({"version": 1})).unwrap();
        assert!(!old.owner_paste_chunks);
        assert!(!old.takeover_correlation);
    }

    #[test]
    fn browser_policy_mismatch_is_additive_and_omitted_when_absent() {
        let old: MachineProfile =
            serde_json::from_value(serde_json::json!({"version": PROTOCOL_VERSION, "shell": true}))
                .unwrap();
        assert!(old.browser_policy_mismatch.is_none());
        let encoded = serde_json::to_value(&old).unwrap();
        assert!(encoded.get("browser_policy_mismatch").is_none());

        let with_mismatch = MachineProfile {
            version: PROTOCOL_VERSION,
            browser: Some(true),
            browser_policy_mismatch: Some(BrowserPolicyMismatch {
                reason: BROWSER_POLICY_MISMATCH_REASON.into(),
                setup_command: "nyxid node setup --machine --browser".into(),
            }),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&with_mismatch).unwrap();
        assert_eq!(
            encoded["browser_policy_mismatch"]["reason"],
            BROWSER_POLICY_MISMATCH_REASON
        );
        assert_eq!(
            encoded["browser_policy_mismatch"]["setup_command"],
            "nyxid node setup --machine --browser"
        );
        let decoded: MachineProfile = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, with_mismatch);
    }
}
