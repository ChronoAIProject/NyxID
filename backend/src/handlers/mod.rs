pub mod account_credit_status;
pub mod admin;
pub mod admin_anonymous_endpoints;
pub mod admin_billing;
#[cfg(test)]
mod admin_billing_tests;
pub(crate) mod admin_encrypted_census;
pub mod admin_encrypted_records;
pub mod admin_feature_flags;
pub mod admin_groups;
pub mod admin_helpers;
pub(crate) mod admin_key_lifecycle;
pub mod admin_nodes;
pub mod admin_ownership;
pub mod admin_personal_erasure;
pub mod admin_platform_credentials;
pub mod admin_roles;
pub mod admin_sa_connections;
pub mod admin_sa_providers;
pub(crate) mod admin_sandbox_policies;
pub mod admin_sandbox_rates;
pub mod admin_sandbox_settings;
#[cfg(test)]
mod admin_sandbox_usage_tests;
pub mod admin_service_accounts;
pub mod admin_upload_retention;
pub mod admin_usage;
pub mod agent_bindings;
pub mod agent_skill_drafts;
pub mod api_keys;
pub mod approvals;
pub mod assistant_action_effects;
pub mod assistant_action_effects_endpoints;
pub mod assistant_action_effects_keys;
pub mod assistant_action_effects_nodes;
pub mod assistant_action_effects_org;
pub mod assistant_action_effects_providers;
pub mod assistant_action_effects_services;
pub mod assistant_actions;
pub mod assistant_agent_learning;
pub mod assistant_direct;
#[cfg(test)]
mod assistant_handoff_test_upstream;
pub mod assistant_key_request;
pub mod assistant_readiness;
pub mod assistant_sharing;
pub mod auth;
pub mod auth_agent_key;
pub mod auth_device;
pub mod billing;
pub mod billing_credit_schedules;
pub mod billing_credits;
pub mod billing_funding_links;
pub mod billing_offers;
#[cfg(test)]
mod billing_offers_tests;
pub mod billing_refills;
pub mod billing_transfers;
pub(crate) mod body_limit;
pub mod brand_icons;
pub mod broker_bindings;
pub mod browser_sso;
pub mod catalog;
pub(crate) mod catalog_authority;
pub mod channel_bots;
pub mod channel_connect_links;
pub mod channel_conversations;
pub mod channel_events;
pub(crate) mod channel_guest_setup;
pub mod channel_managed;
#[cfg(test)]
pub(crate) mod channel_managed_tests;
pub mod channel_relay;
pub mod channel_relay_request;
pub mod channel_webhooks;
pub mod channel_whatsapp_native;
pub mod cli_pairings;
pub mod codex_connection;
pub mod connect_links;
pub mod connections;
pub mod consent;
pub(crate) mod creation;
pub mod credential_accept;
#[cfg(test)]
pub(crate) mod credential_record_fixtures;
pub mod credential_verification;
pub(crate) mod current_identity;
pub mod delegation;
pub mod demo;
pub mod developer_apps;
pub mod device_tokens;
pub mod devices;
pub mod docs;
pub(crate) mod email_verification;
pub mod endpoints;
pub mod exact_service_approvals;
pub mod guest_handoff;
pub mod guild;
pub mod health;
pub mod invite_codes;
#[cfg(test)]
mod key_authority_audit_tests;
pub mod key_updates;
pub mod keys;
pub mod llm_gateway;
pub mod llms_txt;
pub mod login_approval;
pub(crate) mod login_client_context;
pub mod login_code;
pub(crate) mod managed_executions;
pub mod mcp;
pub mod mcp_transport;
pub mod mfa;
pub mod mobile_app_links;
pub(crate) mod mobile_redirect;
pub mod model_credit_eligibility;
pub mod node_admin;
pub mod node_agent;
#[cfg(test)]
mod node_lifecycle_audit_tests;
pub mod node_ws;
pub mod notifications;
pub mod oauth;
pub(crate) mod oauth_app_consent;
pub mod oauth_consent_disclosure;
pub(crate) mod oauth_consent_response;
pub mod oidc_discovery;
pub mod openclaw_channel;
pub mod oracle_login_profiles;
pub mod oracle_pools;
pub mod oracle_tasks;
pub mod oracle_worker;
pub mod oracle_worker_bundle;
pub mod oracle_workers;
pub mod org_role_scopes;
pub mod orgs;
#[cfg(test)]
mod password_change_tests;
pub mod platform_binding;
pub mod platform_bots;
pub mod platform_personal_bindings;
pub mod platform_public_model;
pub mod platform_setups;
pub mod providers;
pub mod proxy;
pub mod public_mcp;
pub mod public_proxy;
pub mod runtime_config;
pub mod sandbox_billing;
pub mod service_account_key_reads;
#[cfg(test)]
mod service_account_key_reads_tests;
#[cfg(test)]
mod service_pool_ai_tests;
#[cfg(test)]
mod service_pool_proxy_tests;
pub mod service_pools_handler;
#[cfg(test)]
mod service_pools_tests;
pub mod service_requirements;
pub mod services;
pub(crate) mod services_helpers;
pub mod sessions;
pub mod social_auth;
pub mod ssh_exec;
pub mod ssh_tunnel;
pub mod ssh_web_terminal;
pub mod staging_qr;
pub mod telegram_new;
pub mod trigger_webhooks;
pub mod triggers;
pub mod user_api_keys_external;
pub mod user_credentials;
pub mod user_endpoints;
pub mod user_services_handler;
pub mod user_tokens;
pub mod users;
pub mod webhooks;

pub mod catalog_curation;
#[cfg(test)]
mod catalog_editor_tests;
#[cfg(test)]
mod catalog_platform_key_audit_tests;
#[cfg(test)]
mod tools_tests;

pub mod admin_assistant;
pub mod admin_cma_sandbox_reservations;
pub mod assistant_cma_agents;
pub mod assistant_cma_sandboxes;
pub mod assistant_feedback;
#[cfg(test)]
mod assistant_feedback_tests;
pub mod assistant_group;
mod assistant_group_task_worker;
pub mod assistant_group_tasks;
pub mod assistant_model_policy;
pub mod assistant_notifications;
pub mod assistant_nyxagent;
pub mod assistant_onboarding;
pub mod assistant_platform_models;
pub mod assistant_team;
pub mod assistant_workspaces;
pub mod channel_platforms;
#[cfg(test)]
mod curation_tests;
pub mod nyxbot;
pub mod nyxbot_event_bindings;
pub mod options;
pub(crate) mod org_group;

pub mod service_history;
pub mod service_insights;
#[cfg(test)]
mod service_insights_tests;

pub mod channel_activities;
pub mod machine_activity;
pub mod machine_cancel;
pub mod machine_tools;
pub mod machine_update;
pub mod saved_logins;

pub mod machine_desktop;
pub mod machine_gateway;

pub mod machine_setup;

pub mod trigger_scheduler;

pub mod assistant_schedules;

pub(crate) mod trigger_schedule_dto;

pub mod agent_skills;
pub mod assistant_uploads;
pub mod permission_keys;

mod assistant_titles;
pub mod assistant_voice;

pub mod machine_access;
pub mod machine_external_execution;
pub mod remote_machine_compat;

pub mod admin_utility_inference;

pub mod service_preference;
pub mod tools;

pub mod service_concurrency;
#[cfg(test)]
mod service_preference_tests;

pub mod catalog_icons;

pub mod machine_external_grant;
#[cfg(test)]
mod machine_followups_audit_tests;
#[cfg(test)]
mod machine_platform_audit_tests;

#[cfg(test)]
mod tools_manager_tests;

pub mod assistant_invocations;
pub mod call_adapters;

pub mod platform_help;

pub mod telegram_managers;

pub mod nyxbot_gateway_releases;

pub mod billing_benefits;
pub mod monitoring;

pub mod collaboration_group;

pub mod cma_sessions;
pub mod org_specialist_channels;

pub(crate) mod execution_permission_resume;
pub(crate) mod invocation_diagnostics;

pub mod assistant_system_skills;
mod platform_model_gateway;
pub mod platform_models;
pub mod skill_template_catalog;

pub mod channel_meta;
pub mod crash_reports;

pub mod zoho_lark_transfer;
