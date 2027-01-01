pub mod agent_key_login_request;
pub mod agent_operation_scope;
pub mod agent_service_binding;
pub mod anonymous_endpoint_usage;
pub mod api_creation_receipt;
pub mod api_key;
pub mod api_key_credential;
pub mod approval_grant;
pub mod approval_request;
pub mod assistant_action_receipt;
pub mod assistant_resource;
pub mod assistant_sharing;
pub mod assistant_voice_announcement;
pub mod assistant_wire_log;
pub mod audit_log;
pub mod auth_device_code;
pub mod authorization_code;
pub mod billing_country_tax_state;
pub mod billing_credit_transfer;
pub mod billing_funding_link;
pub mod billing_fx;
pub mod billing_lago_customer_claim;
pub mod billing_ledger;
pub mod billing_plan_sync;
pub mod billing_profile;
pub mod billing_rate_cache;
pub mod billing_rate_epoch;
pub mod billing_target;
pub mod billing_tax_plan_epoch;
pub mod billing_tax_profile;
pub mod billing_topup_session;
pub mod billing_transferred_purchase_lot;
pub mod billing_usage_comparison;
pub mod billing_usage_delivery;
pub mod billing_wallet;
pub mod billing_wallet_setup;
pub mod bson_bytes;
pub mod bson_datetime;
pub mod catalog_delegation_grant;
pub mod catalog_identity_reconciliation;
pub mod chain_verify_status;
pub mod channel_bot;
pub mod channel_connect_link;
pub mod channel_conversation;
pub mod channel_event_log;
pub mod channel_guest_access;
pub mod channel_guest_personal_record;
pub mod channel_guest_policy;
pub mod channel_guest_setup;
pub mod channel_message;
pub mod channel_reply_delivery;
pub mod channel_send_claim;
pub mod channel_text_delivery;
pub mod channel_thread;
pub mod channel_thread_follow;
pub mod channel_whatsapp_native;
pub mod cli_pairing;
pub mod connect_link;
pub mod consent;
#[allow(dead_code)]
pub mod coordination;
pub mod credential_verification;
pub mod credit_grant;
pub mod credit_offer;
pub mod credit_refill;
pub mod credit_schedule;
pub mod credit_schedule_period;
pub mod credit_schedule_recipient;
pub mod default_request_header;
pub mod device_code;
pub mod device_onboard_credential;
pub mod device_pubkey_lockout;
pub mod downstream_service;
pub mod durable_operation_execution;
pub mod durable_operation_grant;
pub mod execution_enrollment_job;
pub mod execution_enrollment_repair;
pub mod execution_permission;
pub mod execution_proposal;
pub mod feature_flag_definition;
pub mod feature_flag_metadata;
pub mod feature_flag_override;
pub mod group;
pub mod guild_answer;
pub mod guild_event;
pub mod guild_link;
pub mod guild_review;
pub mod guild_run;
pub mod guild_share;
pub mod guild_turn;
pub mod hmac_keyset;
pub mod invite_code;
pub mod invocation_diagnostic;
pub mod login_approval;
pub mod login_client_context;
pub mod login_code;
pub mod login_grant;
pub mod managed_execution;
pub mod mcp_notification;
pub mod mcp_program_run;
pub mod mcp_session;
pub mod mfa_factor;
pub mod mobile_social;
pub mod node;
pub mod node_credential_desired;
pub mod node_pending_credential;
pub mod node_registration_token;
pub mod node_service_binding;
pub mod notification_channel;
pub mod nullable_field;
pub mod oauth_broker_binding;
pub mod oauth_client;
pub mod oauth_consent_request;
pub mod oauth_flow_kind;
pub mod oauth_state;
pub mod oracle_login_profile;
pub mod oracle_login_snapshot;
pub mod oracle_pool;
pub mod oracle_session;
pub mod oracle_task;
pub mod oracle_worker;
pub mod oracle_worker_command;
pub mod org_invite;
pub mod org_membership;
pub mod org_role_scope;
pub mod ownership_transfer;
pub mod personal_erasure;
pub mod platform_binding;
pub mod platform_bot_config;
pub mod platform_bot_runtime_controls;
pub mod platform_credential;
pub mod platform_link_intent;
pub mod platform_manager_ingress;
pub mod platform_manager_management;
pub mod platform_personal_binding;
pub mod platform_public_budget;
pub mod platform_public_session;
pub mod platform_public_turn;
pub mod platform_settings;
pub mod platform_setup;
pub mod provider_config;
pub mod pushed_authorization_request;
pub mod realtime_session;
pub mod refresh_token;
pub mod reply_token_use;
pub mod role;
pub mod security_capability_activation;
pub mod security_effect_intent;
pub mod security_replica;
pub mod service_account;
pub mod service_account_key_read_grant;
pub mod service_account_token;
pub mod service_approval_config;
pub mod service_billing;
pub mod service_endpoint;
pub mod service_pool;
pub mod service_pool_member_health;
pub mod service_provider_requirement;
pub mod session;
pub mod social_invite_flow;
pub mod ssh_auth_mode;
pub mod startup_diagnostic;
pub mod telegram_bot_claim;
pub mod telegram_bot_request;
pub mod telemetry_erasure_job;
pub mod trigger;
pub mod trigger_delivery;
pub mod usage_allowance;
pub mod usage_allowance_period;
pub mod usage_checkpoint;
pub mod usage_meter;
pub mod user;
pub mod user_api_key;
pub mod user_endpoint;
pub mod user_provider_credentials;
pub mod user_provider_token;
pub mod user_service;
pub mod user_service_connection;
pub mod workspace_cma_link;
pub mod workspace_github_hook;
pub mod workspace_proposal;
pub mod workspace_request;
pub mod workspace_template;
pub mod ws_frame_injection;

pub mod accepted_answer;
pub mod assistant_acknowledgement;
pub mod assistant_agent;
pub mod assistant_agent_credential;
pub mod assistant_agent_learning;
pub mod assistant_attachment;
pub mod assistant_channel_media;
pub mod assistant_checkpoint;
pub mod assistant_cma_agent;
pub mod assistant_cma_sandbox;
pub mod assistant_conversation;
pub mod assistant_direct_handoff;
pub mod assistant_group;
pub mod assistant_group_collaboration;
pub mod assistant_group_task;
pub mod assistant_message;
pub mod assistant_message_feedback;
pub mod assistant_model_policy;
pub mod assistant_notification;
pub mod assistant_onboarding;
pub mod assistant_platform_model;
pub mod assistant_settings;
pub mod assistant_skill_draft_attempt;
pub mod assistant_wake;
pub mod catalog_skill_revision;
pub mod channel_delivery;
pub mod channel_email;
pub mod guest_approval_refusal;
pub mod image_preparation;
pub mod nyxbot_channel;
pub mod nyxbot_event_binding;
pub mod nyxbot_gateway_response;
pub mod nyxbot_image_delivery;
pub mod service_change_event;
pub mod usage_rollup_daily;
pub mod usage_rollup_hourly;
pub mod usage_rollup_state;
pub mod usage_workspace;

pub mod channel_activity;

pub mod credits;

pub mod billing_lago_carry;

pub mod machine_desktop;
pub mod machine_job;
pub mod machine_receipt;
pub mod saved_login;
pub mod saved_login_create_receipt;

pub mod machine_setup;
pub mod machine_update;
pub mod pool_recovery_diagnostic;
pub mod trigger_run;
pub mod trigger_schedule;

pub mod assistant_upload;
pub mod assistant_upload_retention;
pub mod image_publication;
pub mod lark_base_write;
pub mod lark_base_write_photo;
pub mod permission_policy;

pub mod assistant_voice;

pub mod assistant_voice_session;
pub mod machine_access;
pub mod machine_free_slot;
pub mod service_concurrency;
pub mod service_preference;

pub mod async_service_operation;

pub mod catalog_icon;

pub mod machine_runtime_billing;
pub mod sandbox_billing;
pub mod sandbox_billing_settings;
pub mod sandbox_rate_card;
pub mod sandbox_usage;

pub mod machine_oauth_consent_request;

pub mod machine_external_execution;
pub mod machine_external_grant;

pub mod platform_installation;
pub mod platform_manager_delivery;

pub mod channel_adapter;
pub mod platform_public_contract;

pub mod platform_entry_discord_installation;

pub mod platform_entry_gateway;

pub mod platform_entry_identity;

pub mod platform_entry_projection;

pub mod assistant_invocation;
pub mod platform_native_reply_handle;

pub mod credit_allocation_request;
pub mod credit_service_limit;
pub mod oauth_delegation_authority;

pub mod platform_help;

pub mod nyxbot_gateway_release;

pub mod discord_gateway;

pub mod assistant_delegated_image;

pub mod assistant_cma_creation;
pub mod cma_session_origin;
pub mod org_channel;
pub mod voice_responses;

pub mod gemini_call_signature;
pub mod generated_artifact;

pub mod platform_model;

pub mod platform_model_tariff;

pub mod execution_permission_channel;

pub mod assistant_system_skills;
pub mod assistant_tool_result;

pub mod assistant_avatar;
pub mod channel_turn_preparation;

pub mod gateway_reply;

pub mod client_error_report;

pub mod client_release_registry;

pub mod channel_meta;
pub mod nyxbot_response_read;

pub mod zoho_lark_transfer;

pub mod ornn_skillset;

pub mod skill_template_catalog;
