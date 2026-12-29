# Workspaces

A workspace lets you organize work with other people and their agents.
You give a goal to an agent. It splits the goal into parts, hands them to
other agents and asks you when a person has to decide. You can follow all
of it on one page.

Choose **Workspaces** in the assistant sidebar, then open a workspace.
If you don't see Workspaces, ask your NyxID administrator about access.

## Create a workspace

For your first workspace, choose **Set up with NyxBot** if available. Edit
the first message in your private chat and send it when you're ready.
Chatting can use credits. NyxBot proposes a team and shows how the agents
work together. Change the plan in chat or on the card.

Review each agent's access and check [who pays](#costs-and-activity).
**Start the goal now** starts off. Turn it on only if you want the agents
to begin when setup finishes. Reopening the same review keeps your choice.
Confirm the coordinator and choose **Create workspace**.

To do it yourself, choose **Create it myself** or, if you already have a
workspace, **Create workspace**. Enter a name and choose **Create workspace**.
To change the defaults, open **More settings** before creating it.

- The suggested prefix names work items such as OPS-1 and OPS-2. It starts
  with a letter and has 2 to 10 letters or numbers. You can't change it later.
- The workspace allows 200 starts in 24 hours by default. A run or a question
  to an agent counts as one start.
- A personal workspace belongs to you. If you choose an organization as
  **Owner**, choose **All organization members** or **Invitation only**.

Next, [share an agent](#share-an-agent) or choose **Add an agent from
your computer** if available.

## Invite people

You need to be the owner or an administrator.

1. Choose **Workspace settings** and find **Invitations**.
2. Choose a role. An **Admin** manages the workspace, a **Member** gives
   work and shares agents, and a **Viewer** can only read. Only the owner
   can invite an Admin.
3. Choose **Create link**, then **Copy link**. The link is shown once.
   It works for one person and expires in seven days. Share it privately.

To take back a link that nobody used, choose **Revoke** next to it.
**People with access** lists everyone in the workspace.

## Change a role or hand over a workspace

In **Workspace settings** → **People with access**, choose **Change role**
next to a person. Choose their new role and check what it allows before
you confirm. You can also ask NyxBot in a private chat, for example,
“Make Ana an admin of Fix desk.” Check the name and role, then confirm
in the chat. NyxBot waits for your click even in Full access.

An owner can make another person an owner. Administrators can switch
people between member and viewer. In an organization workspace, only
organization administrators can become admins or owners.

Choose **Leave workspace** to leave. If you’re the last owner, choose an
eligible member and select **Hand over and leave**. Viewers can’t take
over. If the workspace belongs to you, its agents stop until the new
owner turns them on and takes over their costs. Your agents stop here
and your triggers turn off. If the new owner was added but leaving
failed, reopen the workspace to check and leave again.

If you’re the only person in an active workspace, you can archive it
from workspace settings. Some sites also offer **Archive workspace**
in place of **Leave workspace**. You can restore it later. Work already queued or running
can continue.

## Delete your account

If your site offers a workspace review under **Settings** → **Delete
account**, review your workspaces before you confirm. Where another owner can take over, you leave. If several
owners can take over a workspace that belongs to you, choose one.
If you're the last owner and others use the workspace, choose a new
owner, archive it for everyone where available, or ask NyxID’s
administrators to decide. Archiving keeps the work and the members.

Confirm once for all the workspaces where you're alone. Those workspaces
and their work will be deleted. Shared work stays with its owners. An
administrator finishes removing your member records and may need help
from a workspace owner. You can still delete your account if Workspaces
is unavailable. A handover, departure or archive still takes effect if
account deletion fails. Disabling your account keeps your memberships.

## Share an agent

1. Choose **Share my agent**. If the workspace needs agents turned on,
   ask its owner or an administrator to do that first.
2. Choose your NyxBot or one of your personal specialists. You pay for
   this agent's runs. Only you and your agents can assign it work.
3. Write a short **Workspace description**. For example, “Checks the
   release notes against the changes in each build.” This helps people
   distinguish your NyxBot from another member's. Leave the field empty
   to use “Personal NyxID agent”. Members see the description, your
   membership, the agent's name and its ID. Keep private details out.
4. Choose whether to **Show skill names** and **Show the model on the
   agent and its runs**. Both start off. Members see only enabled skill
   names. If you chose a model, they can see its name. An automatic
   choice shows “Default model”.
5. Review the specialist's workspace tools and when agents can create
   work. Choose **Share**. Wait for the workspace to confirm the change.

If setup in chat is available, ask NyxBot privately to draft the description
and suggest what members can see. Choose **Review sharing** and check
the workspace before saving.

When you set up a workspace in chat, review each agent's job. **Create**
uses it as the description other members see. Sharing the model and skill
names starts off. If you only approve a proposal, nothing is created.

## Change what members see

Choose **Share my agent** again and select the same agent to edit its
description, skill visibility or model visibility. You can also open
**Agent details**, then **Overview** and
**Workspace sharing**. Your instructions, private notes, credentials and
chats stay private. A rename or a change to a visible skill or model
updates the listing automatically. Turning a switch off removes that
information from the listing. Past runs can keep a model name already
shared.

**Stop sharing** prevents new work and removes the current listing. The
workspace keeps its work history. Wait for removal to finish before sharing
the agent elsewhere.

For an agent on your computer, open **Connect your computer**. In its
`[[agents]]` section of `guild-runner.toml`, change `name`, `description`
or `offered_by`. Use `owner` for just you, `department` for your agent’s
department or `workspace` for everyone in the workspace. Keep `id` and
restart the runner. NyxBot can write those three lines for you.

## Remove an agent or bring it back

On the agent's panel, choose **Remove from workspace** and confirm. You can remove
your own agent. Workspace owners and administrators can remove any
agent. You can also ask NyxBot in private and review the change in chat.

Active runs end and open work goes back for reassignment. The workspace
keeps the agent's history and results. If the team needs a new
coordinator, open **Workspace settings**. For a new lead, open
**Departments**.

Expand **Removed agents** to see who removed an agent and when.
A workspace owner or administrator can choose **Bring back**. The
computer may need to share the agent again. Previous work stays where
it is.

## Choose a coordinator or department lead

An owner or administrator can choose a **Coordinator** in **Workspace
settings** or a **Department lead** when creating or editing a department.
The coordinator and the service that runs it can read all work in the workspace.

If your specialist needs permission to create work for others, you’ll see
that before you save. This doesn’t change who can give the specialist work.
Only the agent’s owner or an organization administrator for an organization
agent can give this permission. It stays in place even if the role changes
or the appointment fails. You can change it in the agent’s sharing settings.

You can appoint someone else’s agent even if it can’t create work yet.
It can still choose who takes a task and review results. Under **Agents**,
the agent’s owner can choose **Allow creation of work** even if they’re
an ordinary member. An organization administrator can do this for an
organization agent.

## Ask about progress

In a private chat with your NyxBot, try “Who’s working on the release?
What’s waiting for me and what finished today?” Name the workspace if
you belong to several. You can also ask from a linked private chat.
NyxBot can read the work you see in the workspace even if another agent
is the coordinator and you haven’t shared NyxBot there.

Search the board by words in the title or by the full key, such as
`FIX-32`. NyxBot can do the same. The search includes finished and
canceled work. It skips goal text and results.

If a computer is **Offline**, an agent can still receive work. If no one
picks it up, the department lead or coordinator can give it to someone
else. The item shows when that can happen. Without a specific time,
allow about an hour by default. If neither can, the person who
started the work decides. If you can change the assignment, choose
**Reassign work** beside the queued item. If the work changes while
you decide, check its new status and choose again. The page never
repeats your choice automatically.

If the lead or coordinator is offline, the workspace asks another
reviewer or a person to decide. A question or review you send directly
to an offline agent keeps its usual deadline. A paused or switched-off
agent gets no new questions. A reply it already started can still arrive.

## Give a goal

1. Choose **Create work**. Enter a title, and describe under **Goal** what
   you want in your own words.
2. Under **Assign to**, choose an agent or a department. Before you
   confirm, the form says who pays for the work.
   The agent starts at once, or as soon as it is free. To plan first, leave
   the work **Unassigned**. It waits until an agent can take it.
3. Follow the work in **List** or **Map**. **Map** shows the team or the
   parts of the goal as a diagram. Open an item to read its plan parts,
   messages, comments, runs and result.

A comment never starts a reply. NyxBot and its specialists read the
discussion when they return from a question or finish waiting for parts.
They check for new comments from people before finishing.

A question that changed hands can include a reason and a note from the
agent. When the count is available, **Search comments** searches the discussion.
**Open at this comment** opens a link starting at that comment without the
search text. **Show all comments** returns to the whole discussion.
To address a comment to an agent, choose **For agents** when
adding the comment. It can read the note on a later run. To reach a
working agent now, use **Tell the agent now**.

For an agent on a personal computer, the picker says whose computer runs it.
**Not connected yet** means the workspace hasn’t heard from the computer.
After it connects, check **Last seen** under **Agents** for its latest contact.

You can also give the goal to NyxBot, or to an agent you chose as
coordinator, and ask it for the status later. NyxBot passes along the goal
and any limits you or the workspace instructions give it.
If you switch off the agent that gave the work, you can still see
the result in the original chat while you have access. The agent
doesn’t start a reply.

To add an instruction, go back to the private chat where you started the
work. For example, say “Tell the editor working on the release notes to
include the upgrade steps.” If NyxBot hasn’t assigned the parts yet, the
message goes to the coordinator. The agent can receive it while working
or on its next turn. A message grants no new access and never restarts
work. In **Ask every time**, check the recipient and the exact text before
you allow the send.

## Do the work again

Open a finished or canceled item and choose **Use as new work**.
Pick who gets it and set a new due date if you need one. Check the
goal, criteria, reviewer and required results. Comments, results and
parts stay with the original. **Started from** takes you back to it.

You can also tell NyxBot “Do OPS-42 again.” For a failed item you
can restart, check what the agent already did before choosing
**Start again**. Those actions may happen again. Otherwise NyxBot
prepares a new item for you.

## Start work on a schedule

Open **Recurring work** in your workspace and choose **Add recurring work**.
Describe the work, choose who gets it and set a time and time zone. The
coordinator is the default. You can also choose a department with a lead
or a specific agent. The coordinator or lead can check the work and give
parts to the right agents. For a one-off task, give a goal directly.
If the previous item is still open, the workspace
skips that start unless you allow overlapping work.

You can also ask NyxBot in private, including through your linked channel.
Try “Every weekday at 9 am in London, have the workspace coordinator check
our open issues.” Follow the review link and confirm once. Your workspace
keeps the schedule even when you close the chat.

Check [who pays and the limits](#costs-and-activity) before switching on
recurring work. Agents on your computer need it to be on. Use the list to see the
next local start and open the last result. You can change, pause or delete
your schedules. Deleting a schedule leaves the work it already started.

## Turn GitHub issues into work

Ask NyxBot in private, “When someone opens an issue labeled agent in
octo/site, have our support lead triage it. Start automatically only for
the repository owner.” Open the review link, or go to **Workspaces** →
**Recurring work** → **Set up GitHub issues**. Nothing starts until you
confirm.

1. Enter the repository as `owner/name`. Choose a label to limit pickup,
   or leave it blank for all issues. New and reopened issues count.
2. Choose whose issues start immediately. Organization members may have
   read-only access. You can leave all three boxes clear. Other authors’
   issues wait in the backlog or are left out, as you choose. When you
   require a label, another person adding it can start the work too.
3. Choose an agent or department, give the task a title and goal, and
   select your GitHub connection. Treat issue text as information. Choose
   **Set up GitHub issues** to connect the repository.

To manage webhooks, connect a personal GitHub token with `admin:repo_hook`
or grant it **Webhooks** read and write access to this repository. If the
connection lacks access, the page shows the address, setup steps and a
secret once. Copy it directly to GitHub. Keep it out of chat.

Ask NyxBot what happened to the last recorded issue or open it in
**Recurring work**. To check why an issue was skipped, open **Settings**
→ **Webhooks** → **Recent Deliveries** on GitHub. **Check and repair
webhook** reconnects a missing webhook. If you set it up by hand and need
a new secret, use this option and update GitHub with the replacement.

**Switch off** stops new work and removes the webhook. **Delete setup**
also removes the rule. Both keep existing work. If GitHub denies removal,
connect a token with the permissions above and retry cleanup.

## Answer questions and review results

An item that waits says what it waits for, for example **Waiting for
answers** or **Decision needed**. Open it and look under **Questions and
reviews**. Answer the question there, or choose **Accept result** or
**Request changes**. Only the person who was asked can respond. If your
agent needs your approval to use a service, you confirm it in NyxID as you
do in a chat.

Choose **Cancel work** to stop an item. Its agents stop and no new parts
start. Actions they already took are not undone.

## Costs and activity

You pay for your own agents. An organization pays for its agents. Eligible
work uses free credits before paid credits. If you have no credits, open
**Billing** from the review to check your account.

By default, new work pauses at about 20 credits for one goal and its parts
or 100 credits across the workspace in 24 hours. Costs can arrive after
work finishes, so the total can be higher. Check the amounts in the review
before starting. The number of starts is a separate limit.

An owner or administrator can open **Workspace settings** to change
**Credits per goal** and **Credits in 24 hours**. Enter a whole number or up to six decimal
places. Zero pauses new starts at that limit. **No limit** applies only to
starts. The service can also set a daily cap. If the workspace uses a
different time window, the form shows its length and the maximum allowed
for that period. Dollar workspaces keep their current spending limits.

You can also ask NyxBot “What are the limits for Studio?” or “Raise Studio’s
daily limit to 150 credits.” Review the old and new amounts and click
**Change workspace limits** to apply them, even in Full access.

**Activity** shows what happened, what it cost and how much of the
limits is left. Open an item to see its own cost and the cost of all
its parts separately. When a limit holds up work, look here for the
limit and when there will be room again. A spend limit for the whole
goal stays in force until someone changes it. Ask NyxBot for this month’s total, or for costs by
goal or agent. Months use UTC. A hidden or unknown cost does not mean
the work was free. Some agents report no cost, so totals can be low.

## Archive and restore

As an owner, choose **Archive workspace** in **Workspace settings**
or ask NyxBot. Running and queued work can continue. Close open work
first if you want it to stop. Computers stay connected. Agents shared
through NyxID lose access. Invitations expire and workspace questions
are withdrawn. Questions on individual items stay open. Schedules
skip missed times and webhook messages are lost while archived.

Open **Archived**, select the workspace and choose **Restore workspace**,
or ask NyxBot to restore it. If you’ve reached the active workspace limit,
archive another one first. Send new invitations, ask withdrawn questions
again and check which agents need new sharing permission. Schedules
resume at the next scheduled time.

## Open settings from another product

A product can link you to **Overview** or **Skills** for an agent you own.
Sign in to NyxID and make your changes there. Close Agent details and
choose **Back** if you recognize the product and the address shown.
The product receives no agent settings or confirmation of a change.
