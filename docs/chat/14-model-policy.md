# NyxBot model policy

Administrators set the models people can select and the routes Auto uses for chat, Thinking, channel or automation work, and specialists. Policy applies to the acting person. A specialist owned by an organization uses that organization’s policy. Personal agents use the person’s primary organization while their membership is active. A person override takes precedence over the applicable organization and global policy.

Each scope can supply an ordered `allowed_models` list of up to 32 distinct public model IDs. An omitted list inherits. Without a configured list, normal model discovery and entitlement checks determine the choices. An empty list permits Auto only. The picker preserves the configured order across both model families. Platform pagination applies the list before producing cursors. Each route inherits independently. Up to 16 named specialties can override the specialist route. A configured route must belong to the scope’s effective allowed list. A narrower list filters inherited routes at execution.

Auto considers eligible routes in precedence order, then uses the built-in profile for that kind of work. A policy cannot confer a platform model entitlement, a specialist service grant, a guest credential, or permission to charge an organization. Platform models use the acting person’s existing billing path. The policy lookup uses a single indexed query for up to three documents and has no cross-request cache.

## Preferences and conversation history

[Personal key models](../PLATFORM_MODELS.md#personal-model-keys)
require an explicit choice. Auto skips them even in inherited routes. A saved
personal choice outside the effective list or without live authority fails
with `model_unavailable` and retains the choice for repair.

The model picker lists Auto first. Thinking in Auto selects the Thinking route. A thread or agent can store an explicit allowed model ID. The thread stores this preference separately from its admitted model. When the preference leaves the allowed list, Auto handles the turn and the conversation shows a system note. A later turn can use the saved preference again when it becomes eligible. A change to the model that owns upstream context clears its session, instruction binding and last response and records a model change. Auto exposes its profile label to the owner. Account exports and policy change audits expose the stored preference. Policy routes do not add reasoning effort to platform requests.

With the cohort enabled, `model_choice` takes precedence over the stored execution model, including an explicit pick of `nyxagent/chat` or `nyxagent/research`. When the choice is absent, `nyxagent/chat` means Auto and `nyxagent/research` means Auto with Thinking. An inherited `nyxagent/channel` means Auto for channel and automation work. On a general-purpose agent or ordinary chat it is an explicit profile. Specialists inherit their parent’s preference. Every other stored profile or platform model is an explicit pick. This interpretation applies at admission, inheritance and presentation without a collection migration. A disabled cohort uses the legacy model.

## Administration

First-party human platform administrators read and replace the global policy at `/api/v1/admin/assistant/model-policy` and a person override at `/api/v1/admin/users/{id}/assistant/model-policy`. Active organization administrators manage their organization at `/api/v1/orgs/{id}/assistant/model-policy`. PUT accepts `expected_revision`, optional `allowed_models`, and optional `routes` with `chat`, `thinking`, `channel`, `specialist`, and `specialist_roles`. DELETE on an override accepts its expected revision. A missing override has a null revision. A stale revision returns HTTP 409. Each successful write records the actor and a metadata-only audit event.

The cohort flag `assistant:model-policy` defaults off. Its activation requires observed fleet support. With a cohort enabled, a loss of serving readiness refuses new policy work. Operators drain incompatible replicas before enabling a cohort.
