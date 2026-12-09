pub mod account_export_service;
pub mod action_description;
pub mod admin_assistant_analytics;
pub mod admin_audit_service;
pub mod admin_usage_service;
pub mod admin_user_service;
pub mod agent_binding_service;
pub mod agent_key_introspection;
pub mod agent_operation_scope_service;
pub(crate) mod agent_skill_org_access;
pub mod agent_skill_preload;
pub mod analytics_consent_service;
pub mod analytics_dispatch_service;
pub mod anonymous_endpoint_service;
pub mod api_docs_service;
pub(crate) mod api_key_audit_service;
pub mod api_key_credential_service;
pub mod api_key_mutation_service;
pub mod api_key_scope_service;
pub mod api_key_validation;
pub mod approval_policy;
pub mod approval_presentation;
pub mod approval_service;
pub mod approved_sign_in_policy;
pub mod assistant_action_execution_service;
pub mod assistant_action_receipts;
pub mod assistant_activity;
pub mod assistant_agent_learning;
pub mod assistant_agent_learning_review;
pub mod assistant_cma_agent_service;
pub mod assistant_cma_gateway;
pub(crate) mod assistant_cma_legacy_service;
mod assistant_cma_request_record;
pub mod assistant_cma_reservation_recovery;
pub mod assistant_cma_reservation_service;
pub mod assistant_cma_sandbox_service;
pub(crate) mod assistant_cma_slot_audit;
pub(crate) mod assistant_completion_handoff;
pub mod assistant_direct;
pub mod assistant_engine_policy;
pub mod assistant_engine_worker;
pub mod assistant_feedback_service;
pub(crate) mod assistant_guest_model_setup;
mod assistant_learning_publication;
mod assistant_learning_record;
pub mod assistant_links;
pub mod assistant_memory_recovery;
pub mod assistant_model_observer;
pub mod assistant_org_settings_service;
pub mod assistant_readiness_service;
pub mod assistant_real_work;
pub(crate) mod assistant_record_service;
pub mod assistant_resource_service;
pub mod assistant_service;
pub mod assistant_skill_authoring;
pub mod assistant_start_retry;
pub(crate) mod assistant_stream_checkpoint;
pub mod assistant_tool_files;
pub mod assistant_turn_observability;
pub mod assistant_turn_restart;
pub mod assistant_wire_log_service;
pub(crate) mod attachment_filename;
pub mod audit_chain_service;
pub mod audit_service;
pub mod auth_agent_key_login_service;
pub mod auth_device_service;
pub mod auth_service;
pub mod billing;
pub mod browser_sso_provider;
pub mod browser_sso_rp;
pub mod cae_webhook_service;
pub mod call_channels;
pub mod caller_token_approval;
pub mod catalog_auth_scheme;
pub(crate) mod catalog_credential_record_service;
pub mod catalog_delegation_service;
pub mod catalog_discovery_service;
pub mod catalog_identity_service;
pub mod catalog_import_source;
pub mod catalog_mutation_service;
pub mod catalog_service;
pub mod catalog_spec_registry;
pub mod catalog_spec_sync;
pub mod chain_verify_service;
pub mod channel_adapters;
pub mod channel_admission_service;
pub mod channel_billing_service;
pub mod channel_bot_health;
pub(crate) mod channel_bot_record;
pub mod channel_bot_service;
pub mod channel_bot_turn_service;
pub mod channel_capability;
pub mod channel_connect_link_service;
pub mod channel_connection_webhook_service;
mod channel_credential_continuity;
pub mod channel_credentials;
pub mod channel_delivery_service;
pub mod channel_event_service;
pub(crate) mod channel_guest_access;
pub(crate) mod channel_inbound_diagnostics;
pub mod channel_inbound_service;
pub mod channel_managed;
pub mod channel_media_authority;
pub mod channel_media_events;
pub mod channel_media_fetch;
pub mod channel_media_service;
pub mod channel_native_mentions;
pub mod channel_platform;
pub mod channel_poll_service;
pub mod channel_registration;
pub mod channel_relay_service;
pub mod channel_reply_delivery;
pub mod channel_reply_notice;
pub mod channel_reply_plan;
pub mod channel_routing_service;
pub mod channel_send_service;
mod channel_signing_migration;
pub mod channel_text;
pub mod channel_text_delivery;
pub mod channel_text_preparation;
pub mod channel_thread_follow_service;
pub mod channel_thread_service;
pub mod channel_verification_service;
#[cfg(test)]
pub(crate) mod channel_x_tests;
pub mod chatgpt_translator;
pub mod cli_pairing_service;
pub mod cloud_credential_verify;
pub mod cloud_response_cache;
pub mod cluster_slot_service;
pub mod codex_connection_service;
pub mod connect_link_service;
pub mod connection_expiry_service;
pub(crate) mod connection_record_service;
pub mod connection_service;
pub mod connector_launch_service;
pub mod consent_service;
pub mod content_type;
#[allow(dead_code)]
pub mod coordination_service;
pub mod credential_push_service;
pub(crate) mod credential_record_service;
#[cfg(test)]
mod credential_test_fixtures;
pub mod credential_verification;
pub mod delegation_service;
pub mod destination_routing;
pub mod developer_webhook_service;
pub mod device_code_service;
pub mod dpop_jti_cache;
pub mod durable_operation_grant_service;
pub(crate) mod email_verification_service;
#[allow(
    dead_code,
    reason = "Census capture ships before the family observers and admin runner"
)]
pub mod encrypted_record_census;
pub mod encrypted_record_migration;
pub(crate) mod erasure_admission;
pub mod event_dedup_cache;
pub mod exact_service_approval_service;
pub mod execution_authority;
pub mod execution_permission;
pub mod execution_permission_dispatch;
pub(crate) mod execution_permission_enrollment;
pub mod feature_flag_admin_service;
pub mod feature_flag_service;
pub mod gcp_sa_service;
pub mod google_workspace;
pub mod group_service;
pub(crate) mod hmac_lifecycle_service;
pub mod identity_service;
pub mod ifttt_oauth_service;
pub mod incremental_consent_service;
pub mod internal_auth;
pub mod invite_code_service;
pub(crate) mod job_health;
pub(crate) mod key_lifecycle;
pub mod key_service;
pub mod lark_attachment_tool;
pub mod lark_base_attachment_read;
pub mod lark_im_tool;
pub mod lark_permission;
pub mod llm_gateway_service;
pub mod llm_usage_service;
pub mod login_approval_service;
pub mod login_client_context;
pub mod login_code_service;
pub mod machine_external_source_service;
pub mod managed_execution_service;
pub mod mcp_approval;
pub mod mcp_service;
mod mcp_session_admission;
pub(crate) mod mcp_session_storage;
pub mod mfa_service;
pub mod mobile_social_service;
pub mod node_credential_delivery;
pub mod node_dispatch;
#[cfg(test)]
mod node_dispatch_tests;
pub mod node_fanout_resolver;
pub mod node_metrics_service;
pub mod node_owner_service;
pub mod node_pending_credential_service;
pub mod node_routing_service;
pub mod node_service;
pub mod node_target_service;
pub mod node_ws_manager;
pub mod notification_service;
pub mod notion_evidence;
pub mod oauth_app_source;
pub(crate) mod oauth_broker_record_service;
pub mod oauth_broker_service;
pub mod oauth_client_service;
mod oauth_client_webhook_record;
pub mod oauth_consent_disclosure;
pub mod oauth_consent_request_service;
pub mod oauth_flow;
pub mod oauth_resource_service;
pub mod oauth_revocation;
pub mod oauth_service;
pub(crate) mod oauth_state_record_service;
pub mod openapi_parser;
pub mod openclaw_channel_service;
pub mod operation_descriptor;
pub(crate) mod operation_path;
pub mod oracle_login_profile_service;
pub(crate) mod oracle_login_record_service;
pub mod oracle_login_snapshot_service;
pub mod oracle_mutation_service;
pub mod oracle_pool_service;
pub mod oracle_session_service;
pub mod oracle_task_service;
pub mod oracle_worker_bundle_service;
pub mod oracle_worker_enrollment_service;
pub mod oracle_worker_service;
pub(crate) mod org_access_list;
pub mod org_invite_service;
pub(crate) mod org_membership_authority;
pub mod org_role_scope_service;
pub mod org_service;
pub(crate) mod org_service_approvers;
pub mod org_slug;
pub mod ownership_transfer_access;
pub mod ownership_transfer_service;
#[cfg(test)]
mod ownership_transfer_tests;
pub mod par_service;
pub(crate) mod personal_attribution_service;
pub mod personal_data_registry;
pub mod personal_erasure_orphan_sweep;
pub mod personal_erasure_registry;
pub mod personal_erasure_service;
pub(crate) mod platform_binding_service;
pub(crate) mod platform_bot_authority;
pub(crate) mod platform_bot_config_service;
pub mod platform_bot_runtime_control_service;
pub mod platform_credential_service;
pub mod platform_link_intent_service;
#[allow(dead_code)]
pub mod platform_manager_command_service;
pub(crate) mod platform_manager_contract;
pub mod platform_manager_dispatch_service;
pub mod platform_manager_ingress_service;
pub mod platform_manager_management;
pub mod platform_personal_binding_service;
pub mod platform_personal_owner_lifecycle;
pub mod platform_personal_turn_service;
pub mod platform_public_agent_service;
pub mod platform_public_budget_service;
pub mod platform_public_credential_service;
pub mod platform_public_execution;
pub mod platform_public_policy;
pub mod platform_public_proxy_service;
pub(crate) mod platform_public_record_service;
pub mod platform_public_tools;
pub mod platform_settings_service;
pub(crate) mod platform_setup_record_service;
pub(crate) mod platform_setup_service;
pub mod pool_failover;
pub mod provider_service;
pub mod provider_token_exchange_service;
pub mod proxy_authorization;
pub mod proxy_destination;
#[cfg(test)]
mod proxy_destination_transport_tests;
pub mod proxy_discovery_service;
pub mod proxy_http_response;
pub mod proxy_service;
pub mod push_service;
pub mod raw_attachment_tool;
pub mod rbac_helpers;
pub mod rci_audit_service;
pub(crate) mod record_field_service;
pub(crate) mod registration_email;
pub mod reporting_identity_service;
pub mod resource_adapter;
pub mod resource_request_proof;
pub mod role_service;
pub mod scope_catalog;
pub mod security_effect_service;
pub mod security_readiness_service;
pub mod service_account_key_read_service;
pub mod service_account_service;
pub(crate) mod service_dispatch_guard;
pub(crate) mod service_dispatch_registry;
mod service_display;
pub mod service_endpoint_service;
pub mod service_pool_health_service;
pub mod service_pool_service;
pub mod shared_agent_consent;
pub mod shared_agent_service;
pub(crate) mod shared_agent_transport;
pub mod skill_outline;
pub mod social_auth_service;
pub mod social_token_exchange_service;
pub mod sse_parser;
pub(crate) mod ssh_ca_record_service;
pub mod ssh_service;
pub mod staging_qr;
mod startup_seed_service;
#[cfg(test)]
mod startup_seed_tests;
pub mod telegram_formatting;
pub(crate) mod telegram_media_notice;
pub mod telegram_new_admin;
pub mod telegram_new_api;
pub mod telegram_new_claims;
pub mod telegram_new_connect;
pub mod telegram_new_service;
#[cfg(test)]
pub(crate) mod telegram_new_tests;
pub mod telegram_new_worker;
pub mod telegram_poller;
pub mod telegram_service;
pub mod telemetry_erasure_service;
pub(crate) mod telnyx_platform_service;
pub mod token_exchange_service;
pub mod token_service;
pub mod transaction_service;
pub mod trigger_service;
pub mod unified_key_service;
pub mod url_validation;
pub mod user_api_key_service;
pub mod user_credentials_service;
pub mod user_endpoint_service;
pub mod user_preferences_service;
pub mod user_service_service;
pub mod user_token_service;
pub mod webhook_delivery_service;
pub mod whatsapp_native;
pub mod ws_frame_injector;

pub mod catalog_skill_service;
pub mod curation_grant_service;
pub mod inference_service;
pub mod inference_voice;
#[cfg(test)]
mod inference_voice_tests;
pub mod options_service;
pub mod platform_key_service;
mod service_account_grant_audit;
pub mod service_account_scope_service;

pub mod channel_platform_catalog_service;

pub mod assistant_account_tools;
pub mod assistant_acknowledgement_service;
pub mod assistant_agent_credential_service;
pub mod assistant_checking_notice;
mod assistant_citation_markers;
pub mod assistant_continuation;
pub mod assistant_group_kind;
pub mod assistant_group_service;
pub mod assistant_group_task;
pub mod assistant_instruction_context;
pub mod assistant_job_service_use;
pub mod assistant_live;
pub mod assistant_native_execution;
pub mod assistant_notification_service;
pub mod assistant_nyxagent;
pub mod assistant_nyxagent_egress;
pub(crate) mod assistant_nyxagent_model_cache;
pub mod assistant_nyxagent_runtime;
pub mod assistant_onboarding_connect;
pub mod assistant_onboarding_service;
pub mod assistant_platform_model;
pub mod assistant_platform_reply_decision;
pub mod assistant_profile_routing;
pub mod assistant_service_execution;
pub mod assistant_settings_service;
pub(crate) mod assistant_ssh_session;
pub mod assistant_steering;
pub mod assistant_task_status;
pub mod assistant_team_service;
pub mod assistant_team_tools;
pub mod assistant_wake_service;
pub mod channel_image_audience;
pub mod channel_image_delivery;
pub mod channel_image_preparation;
pub(crate) mod channel_notices;
pub mod channel_retry_ingress;
pub(crate) mod channel_source_result;
pub(crate) mod channel_turn_context;
pub mod channel_turn_delivery;
pub mod collaboration_group_service;
pub mod guest_approval_refusal_service;
pub mod provider_link_service;
pub mod retired_service_service;
pub mod service_history;
pub mod service_insights_activity;
pub mod service_insights_billing;

#[cfg(test)]
mod assistant_access_mode_tests;
#[cfg(test)]
pub(crate) mod assistant_authority_tests;
pub mod usage_workspace_service;

pub mod catalog_editor_catalog_service;
pub mod catalog_editor_proxy_service;
pub mod catalog_editor_service;

pub mod channel_activity_callback_service;
pub mod channel_activity_service;
pub mod machine_activity_service;
pub mod machine_desktop_service;
pub mod machine_gateway_service;
pub mod machine_service;
pub mod machine_tools;
pub mod machine_update_service;
pub mod saved_login_service;

pub mod machine_setup_service;
pub mod remote_machine_adapter;
pub mod remote_machine_bootstrap;
pub mod remote_machine_bootstrap_verifier;
pub mod remote_machine_controller_health;
// Deferred signed-provider contracts are exercised by fixtures only.
#[cfg(test)]
pub mod remote_machine_fence;
mod remote_machine_kubernetes_auth;
pub mod remote_machine_kubernetes_identity;
pub mod remote_machine_runtime;
pub mod remote_machine_usage;

#[cfg(test)]
pub(crate) mod machine_integration_tests;

#[cfg(test)]
mod machine_transport_tests;

pub mod trigger_run_images;
pub mod trigger_schedule;

#[cfg(test)]
mod service_pool_health_tests;

pub mod pool_ai_service;

pub mod service_pool_inspection;

pub mod service_pool_contract;

pub mod service_pool_routing;

#[cfg(test)]
mod agent_operation_scope_tests;
#[cfg(test)]
mod guest_access_tests;
pub mod permission_policy_service;

pub mod agent_skill_service;
pub mod assistant_channel_media;
pub(crate) mod assistant_skill_templates;
pub mod assistant_upload_retention;
pub mod assistant_upload_service;
pub mod attachment_extraction;

pub mod org_agent_service;
pub mod org_group_service;

#[cfg(test)]
pub(crate) mod org_agent_tests;

pub(crate) mod assistant_oneshot_inference;
pub mod assistant_title_service;
pub mod assistant_voice;
#[cfg(test)]
mod org_group_tests;

pub mod machine_access_service;
pub mod remote_machine_configuration;
pub mod remote_machine_operation_service;
#[cfg(test)]
mod remote_machine_operation_tests;
pub mod remote_machine_service;
#[cfg(test)]
mod remote_machine_service_tests;
pub mod voice;

#[cfg(test)]
mod machine_access_tests;

pub mod service_concurrency_service;
pub mod utility_inference_service;

pub mod tool_topics;

pub mod tool_publication_service;

pub mod tools_service;

pub mod async_service_operation;
pub mod cma_operation;
pub mod service_preference_service;
pub mod tool_twin_service;

pub mod catalog_icon_service;

pub mod machine_oauth_consent_service;

pub mod machine_external_grant_service;
pub mod machine_external_service;

pub mod remote_machine_create_recovery;
pub mod remote_machine_delete_recovery;
pub mod remote_machine_delete_retry;
pub mod remote_machine_events;
pub mod remote_machine_manager;
pub mod remote_machine_native;

#[cfg(test)]
pub mod remote_machine_provider;

pub mod remote_machine_quota;

pub mod remote_machine_storage_telemetry;

pub mod platform_provisioning_service;
pub mod remote_machine_reclamation;

pub mod platform_inference_service;

pub mod platform_runtime_service;

pub mod platform_native_receipt_service;

pub mod platform_customer_service;
pub mod platform_guide_service;
#[cfg(test)]
mod platform_lifecycle_acceptance_tests;
#[cfg(test)]
pub(crate) mod platform_onboarding_test_support;
#[cfg(test)]
mod platform_provisioning_acceptance_tests;

pub mod platform_setup_notice_service;

pub mod assistant_access_policy;
pub(crate) mod nyxbot_channel_key;
pub(crate) mod nyxbot_channel_query_service;
pub(crate) mod nyxbot_gateway_policy;
pub(crate) mod nyxbot_gateway_service;
pub mod nyxbot_watch_service;
pub mod tools_manager_service;

pub mod platform_manager_delivery;
pub mod platform_manager_transport;
pub mod platform_pairing_link;

pub mod platform_public_contract_service;

pub(crate) mod platform_chat_presentation;

pub(crate) mod platform_entry_admin_service;

pub(crate) mod platform_entry_credentials;

pub(crate) mod platform_entry_discord_controls;

pub(crate) mod platform_entry_discord_installation;

pub(crate) mod platform_entry_gateway_service;

pub(crate) mod platform_entry_identity;

pub(crate) mod platform_entry_ingress_service;

pub(crate) mod platform_entry_migration;

pub(crate) mod platform_entry_native;

pub(crate) mod platform_entry_receipts;

pub(crate) mod platform_bot_status_service;
pub(crate) mod platform_entry_scope;
pub(crate) mod platform_faq_service;

pub mod assistant_invocation_service;
pub(crate) mod platform_native_reply_service;

pub mod image_publication;
pub mod lark_base_writes;
pub mod session_authority;

pub mod oauth_token_authority_service;

pub mod provider_diagnostics;

pub mod default_header_service;
pub(crate) mod record_storage;

pub(crate) mod trigger_record_service;

pub(crate) mod agent_login_record_service;
pub mod telegram_input;

pub mod platform_help_service;

pub mod telegram_manager_registry;

pub(crate) mod nyxbot_channel_continuity_service;
pub(crate) mod nyxbot_chat_settings_service;
pub(crate) mod nyxbot_event_binding_service;
pub(crate) mod nyxbot_gateway_host_move;
pub(crate) mod nyxbot_gateway_release_service;
pub(crate) mod nyxbot_thread_mutation;
pub(crate) mod nyxbot_thread_reference;

pub mod discord_gateway;
pub mod domain_alias_service;

pub mod assistant_feedback_thread;
#[cfg(test)]
mod shared_agent_tests;

pub(crate) mod accepted_answer_receipt;
pub(crate) mod nyxbot_admission_service;
pub(crate) mod nyxbot_event_record;
pub(crate) mod nyxbot_gateway_source;
pub(crate) mod nyxbot_response_recovery;

pub mod assistant_connection_service;
pub mod monitoring_service;

pub mod assistant_delegated_images;

pub mod assistant_cma_admission;

pub mod assistant_cma_tools;
pub mod cma_session_origin;
pub mod org_channel_service;
pub(crate) mod org_thread_notice;

pub mod generated_artifacts;
pub(crate) mod invocation_diagnostic_service;

pub mod platform_model_execution;
pub mod platform_model_service;

pub(crate) mod execution_permission_channel;

pub mod assistant_activity_decision;
pub mod lark_wiki;
pub mod platform_model_credentials;

pub mod assistant_system_skills_service;
pub mod assistant_tool_result_service;
pub(crate) mod catalog_endpoint_service;
pub(crate) mod channel_supplemental_delivery;

pub mod shutdown;

#[cfg(test)]
pub(crate) mod durable_wake_tests;

pub mod channel_turn_preparation;

pub mod nyxbot_dispatch_identity;

pub(crate) mod service_account_connection_audit;
#[cfg(test)]
mod service_account_connection_audit_tests;

pub mod crash_report_service;

pub mod crash_report_export;

pub mod nyxbot_response_read;

pub mod channel_meta_service;

pub(crate) mod nyxbot_channel_connection_service;
pub(crate) mod nyxbot_channel_setup_service;

pub mod assistant_avatar_service;
pub(crate) mod channel_meta_journal_erasure;
pub mod channel_meta_management_service;

pub mod zoho_lark_transfer;

pub mod agent_skillset_service;

pub mod skill_template_catalog_service;

#[cfg(all(test, unix))]
mod apex_live_app_tests;
pub(crate) mod apex_oauth_service;
pub(crate) mod client_assertion_service;
pub(crate) mod oauth_client_auth;

#[cfg(test)]
mod apex_connector_integration_tests;

#[cfg(test)]
mod apex_connector_c2_tests;
