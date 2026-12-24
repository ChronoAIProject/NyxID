# Assistant Chat Wire Contract

## Browser API

Browser routes are relative to `/api/v1/assistant`. NyxAgent and Direct
require a human session. See [NyxAgent](08-nyxagent-engine.md) for durable
threads, streaming, Stop, credentials and recovery. The public static
[actions manifest](06-actions-registry.md), shared action handlers and
`GET /readiness` are unchanged.

The retired actor routes have no handler and return HTTP 404.

| Method | Path |
| --- | --- |
| GET | `/conversations` |
| GET, DELETE | `/conversations/{id}` |
| GET | `/conversations/{id}/state` |
| POST | `/chat`, `/completions` |
| GET | `/wire-logs/{id}` |

NyxID does not fetch or import historical actor transcripts. Old diagnostic
records retain their existing expiry and account-erasure behavior.

## Stateless Direct Chrono-LLM API

All Direct routes use the same human-only assistant mount and resolve the
caller's effective feature grants on every request. When
`experimental:direct-chat-engine` is off they return a not-found-shaped error
without contacting an upstream.

`GET /direct/skills` returns the server's curated `slug` and `label` rows;
`GET /direct/models` returns curated `id`, `label`, and `default` rows;
`GET /direct/efforts` returns curated `id` and `label` rows. No metadata route
accepts a caller-selected service or calls Chrono LLM.

`POST /direct/completions` accepts only:

```json
{
  "messages": [
    { "role": "user", "content": "message" },
    { "role": "assistant", "content": "prior reply" }
  ],
  "model": "gpt-5.5",
  "skill_slug": "nyxid",
  "effort": "xhigh"
}
```

`messages` contains 1-64 user/assistant messages; `model`, `skill_slug`, and
`effort` are optional but, when present, must name a curated row. The server
rejects unknown fields and client-supplied system roles, validates the 256 KiB
body and aggregate-content limits, then rebuilds the upstream body. The rebuilt
body prepends the server-owned base system prompt and optional curated skill,
forces `stream: true` and `stream_options.include_usage: true`, and is sent to
the fixed admin-managed `chrono-llm-public` service at upstream path
`chat/completions`.

`effort` is the only optional field that is **omitted rather than defaulted**:
absent `effort` sends no `reasoning_effort` key at all, leaving the upstream
model's own default and reproducing the pre-effort request byte for byte. When
present it is emitted as `reasoning_effort`. The effort table is curated
server-side and unverified against the live Chrono-LLM contract — the upstream
publishes no effort catalog, so a value the deployed model rejects surfaces as a
4xx on that turn rather than being caught at validation.

The completion route is limited per user to 10 requests per rolling 60 seconds
and 2 concurrent streams. Exceeding either limit returns `429 Too Many
Requests`; the skills, models, and efforts metadata routes do not consume this
limiter.

The response is OpenAI-compatible SSE passed through without creating a NyxID
conversation resource. The frontend interprets content deltas, terminal finish
reasons, error frames, and `[DONE]`, while keeping the local transcript in
memory. `direct-*` IDs are frontend protocol discriminators only: there is no
Direct list, history, state, continuation, or delete HTTP resource. Reload,
logout, or identity change discards the transcript. Direct chat supports no
tools, action cards, approvals, task controls, or attachments.
