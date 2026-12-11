use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "sessions";
pub const MFA_CHALLENGES: &str = "mfa_challenges";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPurpose {
    Authenticated,
    MfaPending,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MfaExemption {
    MobileRollout,
    LegacyMigration,
    ApprovedSignInPolicy,
}

/// Authentication accepts explicit exemptions; ordinary derivation requires verified MFA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MfaAssurance {
    Verified,
    Unverified,
    Legacy,
    MobileExempt,
    ApprovedSignInExempt,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Federation {
    pub issuer: String,
    pub client_id: String,
    pub subject: String,
    pub enrollment_revision: String,
    pub grant: zeroize::Zeroizing<String>,
    pub checked_at: bson::DateTime,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<SessionPurpose>,
    /// Non-secret first-factor method retained on pending MFA challenges.
    /// Completed sessions leave this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfa_method: Option<String>,
    /// Absent/null means a pre-assurance session. Every current writer sets an
    /// explicit bool, including the bounded migration of sid-less refreshes.
    #[serde(default)]
    pub mfa_assured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfa_exemption: Option<MfaExemption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federation: Option<Federation>,
    /// SHA-256 hash of the session token stored in the cookie
    pub token_hash: String,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    pub revoked: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub last_active_at: DateTime<Utc>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("purpose", &self.purpose)
            .field("token_hash", &"[REDACTED]")
            .field("revoked", &self.revoked)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "sessions");
    }

    fn make_session() -> Session {
        Session {
            purpose: Some(crate::models::session::SessionPurpose::Authenticated),
            mfa_method: None,
            mfa_assured: Some(false),
            mfa_exemption: None,
            federation: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            token_hash: "abcdef0123456789".to_string(),
            ip_address: Some("127.0.0.1".to_string()),
            user_agent: Some("test-agent".to_string()),
            expires_at: Utc::now(),
            revoked: false,
            created_at: Utc::now(),
            last_active_at: Utc::now(),
        }
    }

    #[test]
    fn bson_roundtrip() {
        let session = make_session();
        let doc = bson::to_document(&session).expect("serialize");
        assert!(doc.get_str("_id").is_ok());
        let restored: Session = bson::from_document(doc).expect("deserialize");
        assert_eq!(session.id, restored.id);
        assert_eq!(session.user_id, restored.user_id);
        assert_eq!(session.revoked, restored.revoked);
    }

    #[test]
    fn bson_roundtrip_with_nulls() {
        let mut session = make_session();
        session.ip_address = None;
        session.user_agent = None;
        let doc = bson::to_document(&session).expect("serialize");
        let restored: Session = bson::from_document(doc).expect("deserialize");
        assert!(restored.ip_address.is_none());
        assert!(restored.user_agent.is_none());
    }
}
