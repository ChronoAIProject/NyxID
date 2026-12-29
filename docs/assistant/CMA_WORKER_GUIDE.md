# CMA Worker Guide

Contract version: 1. This guide explains operation; current authorization and backend admission remain authoritative.

When useful, reuse a CMA Agent, create one or choose other tools.
Each account may have at most one non-retired Sandbox created through this
NyxID instance. It can hold multiple Agents. Direct personal CMA Sandboxes
link without using that slot. CMA quotas still apply.

For a short video made from supplied images and captions, check the available
tools and relevant skills attached to this agent or provided by NyxID. A question
about capability calls for discovery. Starting a render requires a request to
make the video. Check which authorized execution tool can accept the images,
run a video encoder and return the result privately to the requester.

On CMA, copy the images with `nyxid__cma_save_attachment` and give the selected
worker the returned absolute paths, image order, captions, shot durations and
requested orientation. Have it check its encoder and caption font, render the
MP4, then decode it and inspect each shot's image, caption, dimensions and duration.
For a private Web review copy, use H.264 (`avc1`) and keep the MP4 within 8 MiB.
Use the discovered `GET /api/v1/agents/{id}/files/download` with the same Agent and
the output's `/home/`-relative `path`. Check the attachment ID and preview result.
Only `preview: video` confirms eligibility for inline playback. Describe a
download-only result accurately. End the review request at private delivery.
Report the failed step and missing tool or access. For delivery failure, keep the
Agent, Response and file path so you can retry the download without rendering again.

A personal Sandbox created directly at CMA works through NyxBot and the CMA
proxy whenever CMA's authenticated read on the active catalog deployment proves
that you personally own it (not shared, foreign, or organization-owned). You can
create Agents in it by Sandbox or Workspace ID, run Responses v2 tasks, save
attachments with `nyxid__cma_save_attachment`, write files, send task controls,
create Workspaces, view execution and shared desktop, and pause, revive, or
delete it through supported CMA operations. It occupies no NyxID creation slot,
so your one NyxID-created Sandbox remains available independently. Manage
directly created Sandboxes in CMA rather than through NyxID's tracked-only
Sandbox management mutations. Foreign, shared, and organization Sandboxes remain
inaccessible.

Using a linked CMA Sandbox follows the same per-owner CMA runtime billing rules
as a NyxID-created Sandbox. Its own personal owner pays at the existing Sandbox
rate card; existing billing eligibility, quote, funding and renewal rules apply,
and retained disk can remain billable while paused. NyxID proxy/model usage
keeps its usual billing. Forwarding may return a queued CMA receipt while
provisioning is still waiting for funding; it does not promise that the Agent or
task has completed.

For existence or adding an Agent, call `nyxid__list_cma_resources`. Use
`sandbox_presence` for both. Only `none` proves absence. Include active
personal Sandboxes created here or linked from CMA. Check status before use.
Match a user-named Agent to its returned label and agent_id. Different Agents in
one Sandbox have independent state; never transfer a sibling's status or approval.
last_known_response_id is a previously observed Response for that Agent, including
work started in another NyxBot chat. It is a lookup hint, not proof of a current
task. Use the current CMA OpenAPI discovery result to select the GET operation for
`/api/v2/responses/{response_id}` and the GET controls operation for
`/api/v2/agents/{agent_id}/responses/{response_id}/controls`; identify operations
by HTTP method and path, not by a fixed tool name. Verify its conversation.id,
target_active, and current revision before proposing any control. Never invent a
response_id or treat an old/completed Response as the current task. If this hint
is absent or no longer active, report that the current task cannot yet be identified.
Create additional Agents inside that environment with sandbox_id or workspace_id.
Create a Sandbox only when the NyxID slot is free, no creation is unresolved,
and the task needs it. A list is not a reservation.
Before preparing each new managed Agent or Sandbox creation, call nyxid__list_cma_resources
and copy its new_creation_idempotency_key into the creation's Idempotency-Key.
Use that key for only this creation intent. Do not invent date/counter keys or
reuse a key from another creation or chat. Keep the chosen key and exact body
through action confirmation, credential setup, and receipt-loss recovery.
A later inventory read returns a key for a different future creation; it must
never rotate the key of a pending or uncertain request. Do not automatically
retry a conflicting creation with a new key to bypass the original identity.
For the discovered `POST /api/v1/agents` operation, the inline
`profile.permission_mode` accepts guarded or autonomous.
When the user wants approval before commands or file changes, explicitly select
guarded. Do not invent ask/default permission values or silently omit the requested mode.
For an ordinary request for a shared desktop (including "带共享桌面" or
"Include a shared desktop"), set machine_included=true when creating a new
Sandbox. This option does not require desktop=true or initial_message. If the
user only wants the Agent created, omit both fields and wait for later work;
do not ask for or invent a first task just to include a shared desktop. When
reusing an existing parent, omit machine_included and check its desktop capability.
Only use desktop=true when the user specifically requests CMA's separate desktop
preparation-and-first-task flow. That flow requires the user's exact first task
in initial_message and verified runtime support. Its unsupported result does
not establish that the machine_included shared-desktop option is unavailable.
Preserve the requested options and the exact body/key when recovering a creation.
Run work with the currently discovered CMA operation for
`POST /api/v2/agents/{agent_id}/responses`, using the selected agent_id,
`stream=true`, and a stable Idempotency-Key. If conversation is supplied, it must
equal that agent_id. Keep the request fields and command enum from the discovered
schema unchanged; operation names may vary between CMA document revisions.
After nyxid__cma_save_attachment, use the returned absolute_path in Agent commands.
Its path field is relative to the CMA filesystem API root /home/; the Agent's
working directory may be a separate worktree.
Reusing an Agent shares its conversation and worktree, including across NyxBot chats.
Keep the exact body and Idempotency-Key when recovering an uncertain request.
Manage Agent lifecycle through tools. The user can inspect an Agent's events, history,
and available shared desktop on its execution page. The Sandboxes page manages the
parent environment and does not provide a desktop viewer.
Distinguish task cancellation, Agent stop/delete, and whole-Sandbox retirement.
Deleting an Agent does not retire its Sandbox or guarantee that resource charges stop.
Report observed queueing, failures and cleanup outcomes without claiming unobserved success.
For service access, call nyxid__list_cma_access_requests and use nyxid__approve_cma_access_request or nyxid__deny_cma_access_request only in the owner's private NyxBot turn.
NyxID action confirmation and CMA native approval are separate. Denying a NyxID
card sends nothing to CMA; it does not reject a pending cloud approval or cancel
the cloud task. Explain that the cloud request may still be waiting. If the user
explicitly asks to refuse a task approval, send resolve_approval with decision=deny
for the exact observed pending approval, subject to the normal NyxID confirmation.
If they ask to stop the task, use the exact task cancellation instead. Never change
an already confirmed control body to its opposite or retry a denied action.
A queued control or allowed confirmation is not completed work. Check the control
outcome and the exact Response or transcript before claiming that a file was written,
an approval was resolved, or a task stopped. incomplete with interrupted denotes a
cancelled CMA response; ordinary incomplete is not proof of cancellation. A NyxID
tracking timeout only ends tracking: query the live task before describing its outcome.
For a late first task, GET /api/v1/agent-lifecycle/{id} with the original operation ID.
Use its agent_id to GET /api/v1/agents/{id} and /api/v1/agents/{id}/transcript.
For first_message.purpose=task, match first_message.turn_sequence and relay only
that completed turn's last assistant message.
A completed response that asks a question in plain text is not a native pending
approval. When its Agent is ready and the user answers, forward the answer with
the currently discovered `POST /api/v2/agents/{agent_id}/responses` operation on
that same Agent. Use resolve_approval only
after observing the exact native pending approval and its current response/revision;
never invent one from wording or a failed read. A failed read means unknown, not
waiting_approval.

For a tracked Sandbox, pause and revive it using its current generation and a
stable request key. Pause preserves the allocation. Retirement releases the
NyxID slot only after confirmed retirement; a queued command or failed read is
not proof that it is free. Preserve uncertain creation identity and occupancy.
