# Assistant Stream Protocol

The [NyxAgent engine](08-nyxagent-engine.md) owns durable turn execution,
subscription and recovery. Closing a browser stream does not stop a worker.
The [Direct endpoint](02-wire-contract.md#stateless-direct-chrono-llm-api)
streams OpenAI-compatible deltas into a memory-only conversation. Neither
transport uses the retired actor event stream or its state projection.

See [smooth text streaming](smooth-streaming.md) for presentation.

## Generated result metadata

Enabled owner history and active-turn attachments add optional `filename`, `source`,
`result_version`, `preview_kind` and RFC3339 `expires_at`, with string origin
`generated_artifact`. Assistant messages may add `artifact_delivery` containing
`state`, `count`, `recovery_available` and indexed `rejected` outcomes. Readers
accept future strings/counts and fall back to download/neutral status. Responses
expose no source path, operation ID or content digest. These fields are hidden
while the flag is off. Live media events are unchanged and do not prove durable
file delivery. The browser constructs the authenticated download and empty-body
recovery endpoints from its existing conversation/message IDs.
