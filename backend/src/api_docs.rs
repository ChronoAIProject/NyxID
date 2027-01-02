mod management;
use management::Management;
mod operation_schemas;
pub(crate) use operation_schemas::*;
#[cfg(test)]
pub(crate) mod contract_tests;

#[derive(utoipa::OpenApi)]
#[openapi(
    modifiers(&SecurityAddon, &Management),
    paths(
        crate::handlers::channel_relay::fetch_attachment,
        crate::handlers::channel_relay_request::reply,
        crate::handlers::channel_relay::send_message,
        crate::handlers::channel_relay::list_agent_conversations,
        crate::handlers::channel_relay::update_reply,
        crate::handlers::channel_conversations::list_conversation_messages,
        crate::handlers::channel_conversations::list_conversations,
        crate::handlers::channel_conversations::create_conversation,
        crate::handlers::channel_conversations::get_conversation,
        crate::handlers::channel_conversations::update_conversation,
        crate::handlers::channel_conversations::delete_conversation,
        crate::handlers::channel_managed::complete,
        crate::handlers::channel_managed::bootstrap,
        crate::handlers::channel_managed::start,
        crate::handlers::channel_managed::reregister,
        crate::handlers::channel_managed::reconnect,
        crate::handlers::channel_managed::repair,
        crate::handlers::channel_bots::delete_bot,
        crate::handlers::channel_bots::create_bot,
        crate::handlers::channel_bots::list_bots,
        crate::handlers::channel_bots::get_bot,
        crate::handlers::channel_bots::update_bot,
        crate::handlers::channel_bots::verify_bot,
        crate::handlers::channel_bots::health,
        crate::handlers::channel_bots::resubscribe,
        crate::handlers::channel_bots::telegram_bot_profile,
        crate::handlers::channel_platforms::list_platforms,
        crate::handlers::triggers::create_trigger,
        crate::handlers::triggers::list_triggers,
        crate::handlers::triggers::get_trigger,
        crate::handlers::triggers::delete_trigger,
        crate::handlers::triggers::update_trigger,
        crate::handlers::triggers::rotate_trigger_secret,
        crate::handlers::triggers::rotate_trigger_delivery_secret,
        crate::handlers::triggers::list_trigger_deliveries,
        crate::handlers::triggers::redeliver_trigger_delivery,
        crate::handlers::triggers::replay_trigger_delivery,
        crate::handlers::triggers::setup,
        crate::handlers::triggers::preview,
        crate::handlers::triggers::runs,
        crate::handlers::triggers::run_detail,
        crate::handlers::triggers::run_now,
        crate::handlers::triggers::cancel_run,
        crate::handlers::node_admin::create_registration_token,
        crate::handlers::node_admin::list_nodes,
        crate::handlers::node_admin::list_my_bound_services,
        crate::handlers::node_admin::get_node,
        crate::handlers::node_admin::machine_settings,
        crate::handlers::node_admin::get_node_authorization,
        crate::handlers::node_admin::delete_node,
        crate::handlers::node_admin::rotate_token,
        crate::handlers::node_admin::transfer_node,
        crate::handlers::node_admin::list_admins,
        crate::handlers::node_admin::push_pending_credential,
        crate::handlers::node_admin::push_pending_credential_fan_out,
        crate::handlers::node_admin::get_fan_out_pending_credential,
        crate::handlers::node_admin::get_fan_out_pending_credential_pubkeys,
        crate::handlers::node_admin::post_fan_out_pending_credential_ciphertexts,
        crate::handlers::node_admin::retry_failed_fan_out_pending_credential,
        crate::handlers::node_admin::list_pending_credentials,
        crate::handlers::node_admin::get_pending_credential_pubkey,
        crate::handlers::node_admin::cancel_pending_credential,
        crate::handlers::node_admin::get_pending_credential_authorization,
        crate::handlers::node_admin::init_pending_credential_remote_crypto,
        crate::handlers::node_admin::post_pending_credential_ciphertext,
        crate::handlers::node_admin::list_bindings,
        crate::handlers::node_admin::create_binding,
        crate::handlers::node_admin::update_binding,
        crate::handlers::node_admin::delete_binding,
        crate::handlers::credential_verification::check,
        crate::handlers::current_identity::get_me,
        crate::handlers::oracle_pools::transfer_pool,
        crate::handlers::oracle_pools::delete_pool,
        crate::handlers::llm_gateway::pool_aliases,
        crate::handlers::service_pools_handler::create_pool,
        crate::handlers::service_pools_handler::list_pools,
        crate::handlers::service_pools_handler::get_pool,
        crate::handlers::service_pools_handler::update_pool,
        crate::handlers::service_pools_handler::delete_pool,
        crate::handlers::service_pools_handler::set_members,
        crate::handlers::service_pools_handler::add_member,
        crate::handlers::service_pools_handler::remove_member,
        crate::handlers::service_pools_handler::candidates,
        crate::handlers::service_pools_handler::pool_candidates,
        crate::handlers::service_pools_handler::health,
        crate::handlers::service_pools_handler::reset_health,
        crate::handlers::service_history::get_history,
        crate::handlers::service_history::get_archived,
        crate::handlers::admin_ownership::list_resources,
        crate::handlers::admin_ownership::authorization,
        crate::handlers::admin_ownership::destinations,
        crate::handlers::admin_ownership::preview,
        crate::handlers::admin_ownership::transfer,
        crate::handlers::admin_ownership::incoming,
        crate::handlers::admin_ownership::accept,
        crate::handlers::admin_ownership::decline,
        crate::handlers::admin_ownership::outgoing,
        crate::handlers::admin_ownership::withdraw,
        crate::handlers::admin_usage::get_usage,
        crate::handlers::admin_usage::get_analytics,
        crate::handlers::admin_usage::get_analytics_batch,
        crate::handlers::admin_usage::get_free_grants,
        crate::handlers::admin_usage::get_cohorts,
        crate::handlers::assistant_feedback::thread,
        crate::handlers::billing_benefits::get,
        crate::handlers::admin_usage::get_identities,
        crate::handlers::admin_usage::get_workspace,
        crate::handlers::admin_usage::save_workspace,
        crate::handlers::options::get_options,
        crate::handlers::docs::docs_ui,
        crate::handlers::docs::catalog_ui,
        crate::handlers::docs::openapi_json,
        crate::handlers::docs::asyncapi_json,
        crate::handlers::docs::catalog_spec_json,
        crate::handlers::docs::service_docs_ui,
        crate::handlers::docs::service_openapi_json,
        crate::handlers::docs::service_asyncapi_json,
        crate::handlers::proxy::list_proxy_services,
        crate::handlers::proxy::proxy_request,
        crate::handlers::proxy::proxy_request_by_slug,
        crate::handlers::services::list_services,
        crate::handlers::services::create_service,
        crate::handlers::services::get_service,
        crate::handlers::services::update_service,
        crate::handlers::services::resync_service_identity,
        crate::handlers::services::delete_service,
        crate::handlers::services::get_oidc_credentials,
        crate::handlers::services::update_redirect_uris,
        crate::handlers::services::regenerate_oidc_secret,
        crate::handlers::ssh_tunnel::issue_ssh_certificate,
        crate::handlers::ssh_tunnel::ssh_tunnel_ws,
        // AI Services (unified key management)
        crate::handlers::keys::create_key,
        crate::handlers::keys::list_keys,
        crate::handlers::service_insights::get_insights,
        crate::handlers::service_preference::get,
        crate::handlers::service_preference::put_group,
        crate::handlers::service_preference::release_hidden,
        crate::handlers::keys::get_key,
        crate::handlers::keys::get_key_authorization,
        crate::handlers::monitoring::get,
        crate::handlers::monitoring::save,
        crate::handlers::monitoring::clear,
        crate::handlers::monitoring::validate,
        crate::handlers::monitoring::probe,
        crate::handlers::keys::update_key,
        crate::handlers::keys::delete_key,
        // Hosted bot connection requests
        crate::handlers::channel_connect_links::create,
        crate::handlers::channel_connect_links::get,
        crate::handlers::channel_connect_links::cancel,
        crate::handlers::channel_connect_links::preview,
        crate::handlers::channel_connect_links::decline,
        crate::handlers::channel_connect_links::complete,
        crate::handlers::channel_connect_links::managed_start,
        crate::handlers::channel_connect_links::managed_complete,
        crate::handlers::channel_connect_links::telegram_start,
        crate::handlers::channel_connect_links::retry,
        // Hosted Connect Links
        crate::handlers::connect_links::create_hosted_link,
        crate::handlers::connect_links::get_connect_link,
        crate::handlers::connect_links::cancel_connect_link,
        crate::handlers::connect_links::preview_connect_link,
        crate::handlers::connect_links::cancel_hosted_connect_link,
        crate::handlers::connect_links::complete_connect_link,
        // Agent Key Login
        crate::handlers::auth_agent_key::request,
        crate::handlers::auth_agent_key::poll,
        crate::handlers::auth_agent_key::preview,
        crate::handlers::auth_agent_key::options,
        crate::handlers::auth_agent_key::approve,
        crate::handlers::auth_agent_key::deny,
        crate::handlers::auth_agent_key::get_self,
        crate::handlers::auth_agent_key::delete_self,
        crate::handlers::auth_agent_key::list_credentials,
        crate::handlers::auth_agent_key::revoke_credential,
        // Auth Device Login
        crate::handlers::auth_device::request_auth_device,
        crate::handlers::auth_device::request_auth_device_v2,
        crate::handlers::auth_device::poll_auth_device_v2,
        crate::handlers::auth_device::poll_auth_device_web_v2,
        crate::handlers::auth_device::auth_device_options,
        crate::handlers::login_code::options,
        crate::handlers::login_code::mint,
        crate::handlers::login_code::redeem,
        crate::handlers::login_code::status,
        crate::handlers::login_code::cancel,
        crate::handlers::login_code::revoke,
        crate::handlers::codex_connection::status,
        crate::handlers::codex_connection::import,
        crate::handlers::codex_connection::verify,
        crate::handlers::auth_device::poll_auth_device,
        crate::handlers::auth_device::poll_auth_device_web,
        crate::handlers::auth_device::preview_auth_device,
        crate::handlers::auth_device::approve_auth_device,
        crate::handlers::auth_device::approve_auth_device_agent_key,
        crate::handlers::auth_device::deny_auth_device,
        // Catalog
        crate::handlers::catalog::list_catalog,
        crate::handlers::catalog::get_catalog_entry,
        crate::handlers::catalog::list_catalog_endpoints,
        // Endpoints
        crate::handlers::user_endpoints::list_endpoints,
        crate::handlers::user_endpoints::update_endpoint,
        crate::handlers::user_endpoints::delete_endpoint,
        crate::handlers::user_endpoints::list_openapi_endpoints,
        // External API Keys
        crate::handlers::user_api_keys_external::list_external_api_keys,
        crate::handlers::user_api_keys_external::create_gcp_service_account_key,
        crate::handlers::user_api_keys_external::get_external_api_key_authorization,
        crate::handlers::user_api_keys_external::update_external_api_key,
        crate::handlers::user_api_keys_external::delete_external_api_key,
        // Provider connections
        crate::handlers::user_tokens::disconnect_provider,
        crate::handlers::user_tokens::initiate_oauth_connect,
        crate::handlers::llm_gateway::llm_status,
        // User Services
        crate::handlers::user_services_handler::list_user_services,
        crate::handlers::oauth_consent_disclosure::read,
        crate::handlers::user_services_handler::update_user_service,
        crate::handlers::user_services_handler::patch_user_service_ssh_auth_mode,
        crate::handlers::user_services_handler::delete_user_service,
        // NyxID API Keys
        crate::handlers::api_keys::list_keys,
        crate::handlers::api_keys::get_key,
        crate::handlers::api_keys::get_key_authorization,
        crate::handlers::api_keys::plan_key_scope,
        crate::handlers::api_keys::create_key,
        crate::handlers::api_keys::update_key,
        crate::handlers::api_keys::delete_key,
        crate::handlers::api_keys::rotate_key,
        crate::handlers::api_keys::list_durable_grants,
        crate::handlers::api_keys::revoke_durable_grant,
        crate::handlers::api_keys::reauthorize_durable_grants,
        crate::handlers::api_keys::list_key_usage,
        crate::handlers::api_keys::get_key_usage,
        crate::handlers::api_keys::list_key_operations,
        crate::handlers::api_keys::set_key_operations_http,
        crate::handlers::agent_bindings::create_binding,
        crate::handlers::agent_bindings::list_bindings,
        crate::handlers::agent_bindings::get_binding_authorization,
        crate::handlers::agent_bindings::get_binding_authorization_by_service,
        crate::handlers::agent_bindings::delete_binding,
        crate::handlers::machine_external_grant::get_key,
        crate::handlers::machine_external_grant::put_key,
        crate::handlers::machine_external_grant::revoke_key,
        // Billing
        crate::handlers::billing::get_usage,
        crate::handlers::billing::get_turn_usage,
        crate::handlers::billing::work_export::export,
        crate::handlers::admin_billing::release_profile_tax_guard,
        crate::handlers::admin_billing::list_model_attempts,
        crate::handlers::admin_billing::write_off_model_attempt,
        crate::handlers::admin_billing::reverify_country_tax,
        crate::handlers::admin_billing::list_fx_rates,
        crate::handlers::admin_billing::create_fx_rate,
        crate::handlers::admin_billing::supersede_fx_rate,
        crate::handlers::admin_billing::rederive_fx,
        crate::handlers::billing::get_profile,
        crate::handlers::billing::get_country_tax,
        crate::handlers::billing::put_profile,
        crate::handlers::billing::sync_profile,
        crate::handlers::billing::get_wallet,
        crate::handlers::billing::view_wallet,
        crate::handlers::billing::wallet_readiness,
        crate::handlers::account_credit_status::get,
        crate::handlers::billing::provision_wallet,
        crate::handlers::billing::create_topup,
        crate::handlers::billing_transfers::create,
        crate::handlers::billing_transfers::sources,
        crate::handlers::billing_transfers::list,
        crate::handlers::billing_transfers::detail,
        crate::handlers::billing_funding_links::list,
        crate::handlers::billing_funding_links::create,
        crate::handlers::billing_funding_links::update,
        crate::handlers::billing_funding_links::attach,
        crate::handlers::billing_funding_links::pause,
        crate::handlers::billing_funding_links::resume,
        crate::handlers::billing_funding_links::disconnect,
        crate::handlers::billing::list_topups,
        crate::handlers::billing::invoice_pdf,
        crate::handlers::billing::download_invoice,
        crate::handlers::billing::get_bill,
        crate::handlers::billing::list_invoices,
        crate::handlers::managed_executions::list,
        crate::handlers::managed_executions::get,
        crate::handlers::billing_refills::list_refills,
        crate::handlers::billing_refills::create_refill,
        crate::handlers::billing_refills::get_refill,
        crate::handlers::billing_refills::confirm_refill,
        crate::handlers::billing_refills::stop_refill,
        crate::handlers::billing_offers::list_credit_offers,
        crate::handlers::billing_offers::get_credit_offer,
        crate::handlers::billing_offers::claim_credit_offer,
        crate::handlers::billing_offers::admin_list_credit_offers,
        crate::handlers::billing_offers::create_credit_offer,
        crate::handlers::billing_offers::edit_credit_offer,
        crate::handlers::billing_offers::list_credit_offer_claims,
        crate::handlers::billing_credits::allocate,
        crate::handlers::billing_credits::reclaim,
        crate::handlers::billing_credits::allocation_summary,
        crate::handlers::billing_credit_schedules::allocate_recurring,
        crate::handlers::billing_credit_schedules::edit_allocation_recurring,
        crate::handlers::billing_credits::issue_grant,
        crate::handlers::billing_credits::admin_list_grants,
        crate::handlers::billing_credits::revoke_grant,
        crate::handlers::billing_credits::user_list_grants,
        crate::handlers::billing_credits::create_allowance,
        crate::handlers::billing_credits::admin_list_allowances,
        crate::handlers::billing_credits::update_allowance,
        crate::handlers::billing_credits::replace_allowance_bundle,
        crate::handlers::billing_credits::set_allowance_bundle_active,
        crate::handlers::billing_credits::user_list_allowances,
        crate::handlers::billing_credit_schedules::create_schedule,
        crate::handlers::billing_credit_schedules::list_schedules,
        crate::handlers::billing_credit_schedules::update_schedule,
        crate::handlers::billing_credit_schedules::seed_schedule,
        // Demo
        crate::handlers::demo::get_demo
    ),
    components(
        schemas(
            crate::handlers::channel_bots::ChannelBotListScope,
            crate::handlers::channel_managed::ChannelManagedEvent,
            crate::handlers::billing_transfers::CreateTransferRequest,
            crate::handlers::billing_transfers::TransferResponse,
            crate::handlers::billing_transfers::TransferGrantSource,
            crate::handlers::billing_transfers::TransferWalletSource,
            crate::handlers::billing_transfers::TransferSourcesResponse,
            crate::handlers::billing_transfers::TransferListResponse,
            crate::handlers::billing_funding_links::FundingTermsRequest,
            crate::handlers::billing_funding_links::CreateLinkRequest,
            crate::handlers::billing_funding_links::UpdateLinkRequest,
            crate::handlers::billing_funding_links::RevisionRequest,
            crate::handlers::billing_funding_links::AttachRequest,
            crate::handlers::billing_funding_links::FundingLinkResponse,
            crate::handlers::billing_funding_links::LinkListResponse,
            crate::models::billing_credit_transfer::CreditTransferSourceKind,
            crate::models::billing_credit_transfer::CreditTransferTriggerKind,
            crate::models::billing_credit_transfer::CreditTransferStatus,
            crate::models::billing_funding_link::FundingLinkStatus,
            crate::models::billing_funding_link::FundingLinkPeriodKind,

            crate::models::service_billing::OperationPrice,
            crate::services::inference_service::OperationPricingView,
            crate::services::inference_service::LanePricingView,
            crate::handlers::services::DeclaredOperationResponse,
            crate::services::admin_usage_service::UsageService,
            crate::services::admin_usage_service::UsageOperation,
            crate::handlers::service_history::HistoryResponse,
            crate::handlers::service_history::ArchiveResponse,
            crate::handlers::service_history::AuthorshipResponse,
            crate::services::options_service::OptionsResponse,
            crate::services::options_service::RegisteredOptionsResponse,
            crate::services::options_service::HistoryOptionsResponse,
            crate::services::options_service::OptionItem,
            crate::services::options_service::OptionsFreshness,
            crate::errors::ErrorResponse,
            crate::errors::CreationConflict,
            crate::handlers::auth_agent_key::RequestBody,
            crate::handlers::auth_agent_key::RequestResponse,
            crate::handlers::auth_agent_key::CodeBody,
            crate::handlers::auth_agent_key::PollBody,
            crate::handlers::auth_agent_key::ApproveBody,
            crate::handlers::auth_agent_key::DeliveryResponse,
            crate::handlers::auth_agent_key::PreviewResponse,
            crate::handlers::auth_agent_key::DecisionResponse,
            crate::handlers::auth_agent_key::CredentialResponse,
            crate::handlers::auth_agent_key::CredentialsResponse,
            crate::handlers::auth_agent_key::SelfResponse,
            crate::services::auth_agent_key_login_service::RequestOutput,
            crate::services::auth_agent_key_login_service::NewKeyInput,
            crate::services::auth_agent_key_login_service::Selection,
            crate::services::auth_agent_key_login_service::KeySummary,
            crate::services::auth_agent_key_login_service::ResourceSummary,
            crate::services::auth_agent_key_login_service::LoginOptions,
            crate::models::api_key_credential::CredentialRevokedReason,
            crate::handlers::services::CreateServiceRequest,
            crate::handlers::services::SshServiceConfigRequest,
            crate::handlers::services::SshServiceConfigResponse,
            crate::handlers::services::XChannelBillingResponse,
            crate::handlers::services::UpdateServiceRequest,
            crate::handlers::services::ServiceResponse,
            crate::handlers::services::ServiceListResponse,
            crate::handlers::services_helpers::DeleteServiceResponse,
            crate::handlers::services::OidcCredentialsResponse,
            crate::handlers::services::UpdateRedirectUrisRequest,
            crate::handlers::services::RedirectUrisResponse,
            crate::handlers::services::RegenerateSecretResponse,
            crate::handlers::proxy::ProxyServiceItem,
            crate::handlers::proxy::ProxyServicesResponse,
            crate::handlers::ssh_tunnel::IssueSshCertificateRequest,
            crate::handlers::ssh_tunnel::IssueSshCertificateResponse,
            // AI Services
            crate::handlers::keys::CreateKeyRequest,
            crate::handlers::keys::UpdateKeyRequest,
            crate::handlers::keys::KeyResponse,
            crate::handlers::keys::KeyAuthorizationEvidenceResponse,
            crate::handlers::keys::KeyListResponse,
            crate::handlers::service_preference::ServicePreferenceRequest,
            crate::handlers::service_preference::ServicePreferenceResponse,
            crate::handlers::service_preference::ServicePreferenceGroup,
            crate::handlers::service_preference::ReleaseHiddenPreferenceRequest,
            crate::handlers::keys::DeleteKeyResponse,
            // Hosted Connect Links
            crate::handlers::connect_links::CreateConnectLinkRequest,
            crate::handlers::connect_links::HostedLinkRequest,
            crate::handlers::connect_links::CreateCustomLinkRequest,
            crate::handlers::connect_links::CustomHttpConnection,
            crate::handlers::connect_links::CreateConnectLinkResponse,
            crate::handlers::connect_links::PreviewConnectLinkRequest,
            crate::handlers::connect_links::PreviewConnectLinkResponse,
            crate::handlers::connect_links::ConnectedServiceResponse,
            crate::handlers::connect_links::ConnectLinkStatusResponse,
            crate::handlers::connect_links::CancelHostedConnectLinkRequest,
            crate::handlers::connect_links::CompleteConnectLinkRequest,
            crate::handlers::connect_links::CompleteConnectLinkResponse,
            // Auth Device Login
            crate::handlers::auth_device::AuthDeviceRequestBody,
            crate::handlers::auth_device::AuthDeviceRequestResponse,
            crate::handlers::auth_device::AuthDevicePollBody,
            crate::handlers::auth_device::AuthDevicePollResponse,
            crate::handlers::auth_device::AuthDevicePreviewBody,
            crate::handlers::auth_device::AuthDevicePreviewResponse,
            crate::handlers::auth_device::AuthDeviceApproveBody,
            crate::handlers::auth_device::AuthDeviceDenyBody,
            crate::handlers::auth_device::AuthDeviceDecisionResponse,
            // Catalog
            crate::handlers::catalog::CatalogEntryResponse,
            crate::handlers::catalog::CatalogListResponse,
            crate::handlers::catalog::CatalogEndpointResponse,
            crate::handlers::catalog::CatalogEndpointsListResponse,
            crate::models::downstream_service::ServiceCapabilities,
            // Endpoints
            crate::handlers::user_endpoints::UpdateEndpointRequest,
            crate::handlers::user_endpoints::EndpointResponse,
            crate::handlers::user_endpoints::EndpointListResponse,
            crate::handlers::user_endpoints::UserEndpointOperationResponse,
            crate::handlers::user_endpoints::UserEndpointOperationsResponse,
            // External API Keys
            crate::handlers::user_api_keys_external::UpdateExternalApiKeyRequest,
            crate::handlers::user_api_keys_external::ExternalApiKeyResponse,
            crate::handlers::user_api_keys_external::ExternalApiKeyListResponse,
            crate::handlers::user_api_keys_external::DeleteExternalApiKeyResponse,
            // Provider connections
            crate::handlers::user_tokens::DisconnectProviderResponse,
            // User Services
            crate::handlers::user_services_handler::UpdateUserServiceRequest,
            crate::handlers::user_services_handler::UserServiceResponse,
            crate::handlers::user_services_handler::UserServiceListResponse,
            // NyxID API Keys
            crate::handlers::api_keys::CreateApiKeyRequest,
            crate::handlers::api_keys::UpdateApiKeyRequest,
            crate::handlers::api_keys::ApiKeyScopePlanRequest,
            crate::handlers::api_keys::CreateApiKeyResponse,
            crate::handlers::api_keys::AllowedServiceInfo,
            crate::handlers::api_keys::AllowedNodeInfo,
            crate::handlers::api_keys::ApiKeyResponse,
            crate::handlers::api_keys::ApiKeyAuthorizationEvidenceResponse,
            crate::handlers::api_keys::ApiKeyListResponse,
            crate::handlers::api_keys::DeleteApiKeyResponse,
            crate::handlers::api_keys::DurableGrantReceipt,
            crate::handlers::api_keys::DurableGrantListQuery,
            crate::handlers::api_keys::DurableGrantListResponse,
            crate::handlers::api_keys::ReauthorizeDurableGrantsRequest,
            crate::services::api_key_scope_service::EffectiveScopePlan,
            crate::services::api_key_scope_service::ScopePlanPrincipal,
            crate::services::api_key_scope_service::ScopePlanOwnerType,
            crate::services::api_key_scope_service::ScopePlanServiceGrant,
            crate::services::api_key_scope_service::ScopePlanNodeGrant,
            crate::services::api_key_scope_service::ScopePlanFreshness,
            crate::services::api_key_scope_service::ScopePlanFreshnessMode,
            crate::services::api_key_scope_service::ScopePlanPostCreationDrift,
            crate::services::api_key_scope_service::ScopePlanCompleteness,
            crate::services::api_key_scope_service::ScopePlanRouteCandidateBasis,
            crate::models::api_key::ApiKeyPurpose,
            crate::models::durable_operation_grant::DurableValueConstraint,
            crate::models::durable_operation_grant::DurableParameterConstraint,
            crate::models::durable_operation_grant::DurableBodyConstraint,
            crate::models::durable_operation_grant::DurableOperationConstraints,
            crate::models::durable_operation_grant::DurableUsageWindow,
            crate::models::durable_operation_grant::DurableReplayPolicy,
            crate::models::durable_operation_grant::DurableClientAuditBinding,
            crate::models::durable_operation_grant::DurableOperationSelection,
            crate::models::durable_operation_grant::DurableOperationPlan,
            // Billing
            crate::handlers::billing::BillingUsageResponse,
            crate::handlers::billing::BillingUsageRow,
            crate::handlers::billing::BillingUsageTotals,
            crate::handlers::billing::BillingReadOnlyBlock,
            crate::handlers::billing::TopUpHistoryResponse,
            crate::handlers::billing::TopUpHistoryEntry,
            crate::handlers::billing::InvoiceDownloadResponse,
            crate::handlers::billing::ProvisionWalletRequest,
            crate::handlers::billing::TopUpRequest,
            crate::handlers::billing::BillingWalletResponse,
            crate::handlers::billing::WalletViewResponse,
            crate::handlers::billing::WalletReadinessResponse,
            crate::services::account_credit_status::Observation,
            crate::services::account_credit_status::Allowance,
            crate::handlers::billing::CurrentBillResponse,
            crate::handlers::billing::BillChargeResponse,
            crate::handlers::billing::BillTaxResponse,
            crate::handlers::billing::BillingProfileResponse,
            crate::handlers::billing::BillingCountryTaxResponse,
            crate::models::billing_country_tax_state::CountryTaxReadiness,
            crate::services::billing::country_tax::ReverifyCountryTax,
            crate::services::billing::profile::ProfileUpdate,
            crate::handlers::billing::SgdInvoiceEquivalentResponse,
            crate::handlers::billing::UsageInvoiceResponse,
            crate::handlers::billing::UsageInvoicesResponse,
            crate::handlers::billing::TopUpResponse,
            crate::handlers::managed_executions::ExecutionStatus,
            crate::handlers::billing_credits::IssueGrantRequest,
            crate::handlers::billing_refills::RefillJob,
            crate::handlers::billing_refills::RefillJobs,
            crate::handlers::billing_refills::RefillCommand,
            crate::services::billing::refills::CreateRefill,
            crate::models::credit_refill::RefillMode,
            crate::models::credit_refill::RefillState,
            crate::handlers::billing_offers::CreditOfferReceipt,
            crate::handlers::billing_offers::CreditOfferView,
            crate::handlers::billing_offers::CreditOffers,
            crate::handlers::billing_offers::ClaimCreditOffer,
            crate::handlers::billing_offers::AdminCreditOffer,
            crate::handlers::billing_offers::AdminCreditOffers,
            crate::handlers::billing_offers::AdminOfferClaim,
            crate::handlers::billing_offers::CreditOfferClaims,
            crate::models::credit_offer::OfferAudience,
            crate::models::credit_offer::OfferState,
            crate::services::billing::offers::ClaimState,
            crate::services::billing::offers::admin::CreateCreditOffer,
            crate::services::billing::offers::admin::EditCreditOffer,
            crate::services::billing::offers::admin::OfferLimit,
            crate::services::billing::offers::admin::CreditOfferExpiry,
            crate::handlers::billing_credits::IssueGrantResponse,
            crate::handlers::billing_credits::AllocationOverviewResponse,
            crate::handlers::billing_credits::ServiceLimitResponse,
            crate::services::billing::summaries::AllocationSummary,
            crate::models::credit_service_limit::CreditServiceLimitInput,
            crate::handlers::billing_credits::IssueGrantRecipientResponse,
            crate::handlers::billing_credits::CreditGrantActivationState,
            crate::handlers::billing_credits::CreditGrantResponse,
            crate::handlers::billing_credits::CreditGrantListResponse,
            crate::handlers::billing_credits::CreateAllowanceRequest,
            crate::handlers::billing_credits::CreateAllowanceResponse,
            crate::handlers::billing_credits::AllowanceBundleResponse,
            crate::handlers::billing_credits::ReplaceAllowanceBundleRequest,
            crate::handlers::billing_credits::SetAllowanceBundleActiveRequest,
            crate::services::billing::allowances::AllowanceUnitInput,
            crate::handlers::billing_credits::UpdateAllowanceRequest,
            crate::handlers::billing_credits::UsageAllowanceResponse,
            crate::handlers::billing_credits::UsageAllowanceListResponse,
            crate::handlers::billing_credits::UserAllowanceBalanceResponse,
            crate::handlers::billing_credits::UserAllowanceListResponse,
            crate::handlers::billing_credit_schedules::CreateCreditScheduleRequest,
            crate::handlers::billing_credit_schedules::UpdateCreditScheduleRequest,
            crate::handlers::billing_credit_schedules::CreditSchedulePeriodResponse,
            crate::handlers::billing_credit_schedules::CreditScheduleRecipientResponse,
            crate::handlers::billing_credit_schedules::CreditScheduleResponse,
            crate::handlers::billing_credit_schedules::CreditScheduleListResponse,
            crate::handlers::billing_credit_schedules::SeedCreditScheduleRequest,
            crate::handlers::billing_credit_schedules::SeedCreditScheduleResponse,
            crate::models::billing_target::BillingTargetKind,
            crate::models::billing_target::BillingServiceScope,
            crate::models::credit_grant::CreditGrantStatus,
            crate::models::credit_schedule::CreditExpiryPolicy,
            crate::models::credit_schedule::SchedulePeriod,
            crate::models::credit_schedule::ScheduleRecurrence,
            crate::models::credit_schedule::ScheduleTiming,
            crate::models::credit_schedule_period::SchedulePeriodStatus,
            crate::models::usage_allowance::AllowanceRecurrence,
            // Demo
            crate::handlers::demo::DemoResponse
        )
    ),
    tags(
        (name = "Oracle", description = "Authenticated Oracle pool lifecycle; unreleased until first tagged release containing #1527/#1542"),
        (name = "Agent Key Login", description = "Human-approved CLI enrollment and child credential management"),
        (name = "Docs", description = "NyxID API documentation endpoints"),
        (name = "Proxy Docs", description = "Downstream OpenAPI and AsyncAPI catalog endpoints"),
        (name = "Services", description = "Downstream service management (admin)"),
        (name = "Proxy", description = "Authenticated downstream service discovery"),
        (name = "SSH", description = "SSH certificate issuance and WebSocket tunnel endpoints"),
        (name = "AI Services", description = "Unified key management: auto-provisions endpoint, credential, and proxy routing from catalog or custom input"),
        (name = "Connect Links", description = "Hosted single-use service credential connection flows"),
        (name = "Auth Device Login", description = "First-party device-code login review and decisions"),
        (name = "Catalog", description = "Read-only service catalog for users (admin-created services and providers)"),
        (name = "Endpoints", description = "User-managed target URLs"),
        (name = "External API Keys", description = "User's external API keys and credentials"),
        (name = "User Services", description = "User's proxy routing configuration"),
        (name = "API Keys", description = "NyxID API keys with service and node scope"),
        (name = "Billing", description = "Owner billing wallet and usage endpoints"),
        (name = "Admin Credits", description = "Promotional credit grants and recurring usage allowances"),
        (name = "Demo", description = "First-success verification: returns 200 with no downstream call")
    )
)]
pub struct ApiDoc;

struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};

        openapi
            .components
            .get_or_insert_with(utoipa::openapi::Components::new)
            .add_security_scheme(
                "bearer_auth",
                SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utoipa::OpenApi;

    #[test]
    fn country_tax_paths_and_referenced_schemas_are_in_generated_openapi() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &document["components"]["schemas"];
        let get = &document["paths"]["/api/v1/billing/country-tax"]["get"];
        assert_eq!(
            get["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/BillingCountryTaxResponse"
        );
        assert!(
            schemas["BillingCountryTaxResponse"]["properties"]["status"]
                .to_string()
                .contains("#/components/schemas/CountryTaxReadiness")
        );
        let statuses = schemas["CountryTaxReadiness"]["enum"].as_array().unwrap();
        for status in [
            "ready",
            "provider_retry_pending",
            "tax_config_conflict",
            "eu_auto_tax_guard_held",
        ] {
            assert!(statuses.contains(&serde_json::json!(status)), "{status}");
        }
        let post =
            &document["paths"]["/api/v1/admin/billing/country-tax/{owner_id}/reverify"]["post"];
        assert_eq!(
            post["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ReverifyCountryTax"
        );
        assert!(
            schemas["ReverifyCountryTax"]["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("reason"))
        );
        assert!(post["responses"]["204"].is_object());
        assert!(document["paths"]["/api/v1/billing/billing/country-tax"].is_null());
    }

    #[test]
    fn organization_funding_routes_are_in_generated_openapi() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let paths = &document["paths"];
        for action in ["attach", "pause", "resume", "disconnect"] {
            let endpoint = format!("/api/v1/billing/funding-links/{{id}}/{action}");
            let operation = &paths[endpoint]["post"];
            assert!(
                operation["requestBody"]["content"]["application/json"].is_object(),
                "{action}"
            );
            assert!(operation["security"].is_array(), "{action}");
        }
        let history = &paths["/api/v1/billing/transfers"]["get"]["parameters"];
        for name in [
            "owner_id",
            "destination_org_id",
            "mine_only",
            "period",
            "page",
            "per_page",
        ] {
            assert!(
                history
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|parameter| parameter["name"] == name),
                "{name}"
            );
        }
    }

    #[test]
    fn platform_key_and_lane_contracts_are_in_generated_openapi() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &document["components"]["schemas"];
        for (schema, fields) in [
            (
                "CatalogEntryResponse",
                vec!["inference", "platform_key", "byok_pricing"],
            ),
            (
                "KeyResponse",
                vec!["credential_binding", "platform_key_available"],
            ),
            ("CreateKeyRequest", vec!["use_platform_key"]),
            ("UpdateServiceRequest", vec!["credential"]),
            (
                "ServiceResponse",
                vec![
                    "legacy_public_master",
                    "x_channel_billing",
                    "declared_operations",
                ],
            ),
            ("DeclaredOperationResponse", vec!["operation", "label"]),
            ("LanePricing", vec!["operations"]),
            (
                "OperationPrice",
                vec![
                    "operation",
                    "credits_per_unit",
                    "lago_metric_code",
                    "sync_status",
                ],
            ),
            ("LanePricingView", vec!["operations"]),
            (
                "OperationPricingView",
                vec!["operation", "label", "credits_per_unit", "sync_status"],
            ),
            ("BillingUsageRow", vec!["operation"]),
            ("UsageService", vec!["by_operation"]),
            ("UsageOperation", vec!["operation"]),
            ("UpdateKeyRequest", vec!["use_platform_key"]),
            (
                "ServiceBilling",
                vec!["byok_pricing", "platform_key_pricing", "managed_execution"],
            ),
            ("CreateConnectLinkRequest", vec!["use_platform_key"]),
        ] {
            // Flattened structs render as allOf parts.
            let parts = std::iter::once(&schemas[schema])
                .chain(schemas[schema]["allOf"].as_array().into_iter().flatten());
            let properties: Vec<_> = parts.map(|part| &part["properties"]).collect();
            for field in fields {
                assert!(
                    properties.iter().any(|p| p.get(field).is_some()),
                    "{schema}.{field}"
                );
            }
        }
    }

    #[test]
    fn selectable_login_and_codex_contracts_are_discoverable() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        for (path, method, authenticated) in [
            ("/api/v1/auth/device/v2/request", "post", false),
            ("/api/v1/auth/device/v2/poll", "post", false),
            ("/api/v1/auth/device/v2/poll-web", "post", false),
            ("/api/v1/auth/device/options", "post", true),
            ("/api/v1/auth/device/approve-agent-key", "post", true),
            ("/api/v1/auth/login-code", "post", true),
            ("/api/v1/auth/login-code/options", "post", true),
            ("/api/v1/auth/login-code/redeem", "post", false),
            ("/api/v1/auth/login-code/{id}", "get", true),
            ("/api/v1/auth/login-code/{id}", "delete", true),
            ("/api/v1/auth/login-code/{id}/revoke", "post", true),
            ("/api/v1/providers/codex-connection", "get", true),
            ("/api/v1/providers/codex-connection", "post", true),
            ("/api/v1/providers/codex-connection/verify", "post", true),
            ("/api/v1/billing/executions", "get", true),
            ("/api/v1/billing/executions/{id}", "get", true),
        ] {
            let operation = &document["paths"][path][method];
            assert!(operation.is_object(), "missing {method} {path}");
            assert_eq!(
                operation.get("security").is_some(),
                authenticated,
                "{method} {path}"
            );
            assert!(
                operation["responses"].get("200").is_some(),
                "{method} {path}"
            );
        }
    }

    #[test]
    fn agent_key_login_operations_and_schema_references_are_registered() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let paths = &document["paths"];
        for (path, method, authenticated, body) in [
            ("/api/v1/auth/agent-key/request", "post", false, true),
            ("/api/v1/auth/agent-key/poll", "post", false, true),
            ("/api/v1/auth/agent-key/preview", "post", false, true),
            ("/api/v1/auth/agent-key/options", "post", true, true),
            ("/api/v1/auth/agent-key/approve", "post", true, true),
            ("/api/v1/auth/agent-key/deny", "post", true, true),
            ("/api/v1/auth/agent-key/self", "get", true, false),
            ("/api/v1/auth/agent-key/self", "delete", true, false),
            ("/api/v1/api-keys/{key_id}/credentials", "get", true, false),
            (
                "/api/v1/api-keys/{key_id}/credentials/{credential_id}",
                "delete",
                true,
                false,
            ),
        ] {
            let operation = &paths[path][method];
            assert_eq!(operation["tags"][0], "Agent Key Login", "{method} {path}");
            assert_eq!(operation.get("requestBody").is_some(), body);
            assert_eq!(operation.get("security").is_some(), authenticated);
            for status in ["200", "400", "403", "404", "429", "500"] {
                assert!(
                    operation["responses"].get(status).is_some(),
                    "{method} {path}: {status}"
                );
            }
        }
        fn verify_refs(value: &serde_json::Value, document: &serde_json::Value) {
            match value {
                serde_json::Value::Object(fields) => {
                    if let Some(reference) = fields
                        .get("$ref")
                        .and_then(|v| v.as_str())
                        .and_then(|v| v.strip_prefix('#'))
                    {
                        assert!(
                            document.pointer(reference).is_some(),
                            "unresolved {reference}"
                        );
                    }
                    for value in fields.values() {
                        verify_refs(value, document);
                    }
                }
                serde_json::Value::Array(values) => {
                    for value in values {
                        verify_refs(value, document);
                    }
                }
                _ => {}
            }
        }
        verify_refs(&document, &document);
        let preview = &document["components"]["schemas"]["AgentKeyLoginPreviewResponse"];
        assert!(!preview.to_string().contains("api_key"));
    }
}

#[cfg(test)]
#[path = "secret_trait_tests.rs"]
pub(crate) mod secret_trait_tests;

#[cfg(test)]
#[test]
fn guarded_agent_key_credential_schema_remains_a_string() {
    use utoipa::OpenApi;
    let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
    assert_eq!(
        document["components"]["schemas"]["AgentKeyLoginDeliveryResponse"]["properties"]["credential"]
            ["type"],
        "string"
    );
}
