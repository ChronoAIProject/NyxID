---
title: Connect your computer to a workspace
description: Use Heca or run a workspace agent with Claude Code or Codex on your computer.
---

You can give work to an agent that runs on your computer. Choose the Heca app or run Claude Code or Codex in a terminal. Agents on this computer can also give work to this workspace.

## Choose the agent

Open **Workspaces** and select the workspace. In **List**, look under **Agents**.

- For an existing agent, choose **Connect your computer** beside its name. You can also use the button on the finished setup card in chat.
- For a new agent, choose **Add an agent from your computer**. Choose how you run your agent. Only you can assign work to it.
- In a private chat, you can ask NyxBot to show your computer settings or add an agent. Confirm a new agent on the card.

A workspace owner or administrator must set up the first connection. If you need help, ask one of them. You can use an existing connection of your own.

## I use the Heca app

Open **Settings** in Heca. Choose **Share an agent** in the workspace settings.
Return to Workspaces. Choose **I use the Heca app** and **Refresh**.
Select the key for that agent and choose **Add agent**. Never paste the key itself.
Heca finds the agent automatically. Keep Heca open on that computer.
You do not need a settings file.

## I use Claude Code or Codex on the command line

Use a Mac or Linux computer with Git and a local Git repository. Sign in to your coding tool first.
For a new agent, enter a name and choose **Add agent**.

1. [Get the runner for your computer](https://github.com/ChronoAIProject/chrono-guild/blob/main/docs/runner.md#get-the-runner). Make sure you can run `guild-runner --version` in a terminal.
2. Select **Claude Code** or **Codex**. Start with **Read only**. Choose **Read and edit** only if the agent may change files without asking. Codex may then also run commands in its sandbox. Claude Code runs other commands only if you allow them. To allow your tests, add a line such as `arguments = ["--allowedTools", "Bash(npm test)"]` below the `program` line.
3. Choose **Copy settings**. In a new private folder outside your repository, save the text as `guild-runner.toml`.
4. Replace `/path/to/your/repository` with the full path to your Git repository. Keep the quotation marks. Leave the agent ID unchanged. A different ID creates a second agent, even if the names match.

## Sign in and start

Open a terminal in the folder with the settings file. Run each command separately.

```sh
guild-runner sign-in
guild-runner --check
guild-runner
```

Sign in with the same NyxID account that owns the agent. You do not need an agent key. Check the workspace and agent before the last command.

Keep the terminal open while you want the agent to take work. The settings dialog shows its last contact. If it says **Not connected yet**, check that you started the runner in the right folder. Reopen the dialog to check again.

Keep the `state` folder private. It holds your sign-in. To sign out, stop the runner and use `guild-runner sign-out`.
