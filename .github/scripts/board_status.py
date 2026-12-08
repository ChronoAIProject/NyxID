"""Move closing issues from deployed dev PRs to Stage Review on the org project board."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple


DEFAULT_PROJECT_OWNER = "ChronoAIProject"
DEFAULT_PROJECT_NUMBER = 10
DEFAULT_STATUS_FIELD = "Status"
DEFAULT_TARGET_STATUS = "Stage Review"
DEFAULT_BASE_BRANCH = "dev"
DEFAULT_MAX_PRS = 100

ELIGIBLE_STATUSES = frozenset({"Todo", "In Progress"})
# The board's "Item closed" workflow sets Done when a PR merged into the
# default branch closes its issue, which happens before the staging deploy.
CLOSED_STATUS = "Done"
PR_GRAPHQL_BATCH_SIZE = 25
MAX_PROJECT_PAGES = 100
SUBPROCESS_TIMEOUT = 30

CLOSING_KEYWORDS = (
    "close",
    "closes",
    "closed",
    "fix",
    "fixes",
    "fixed",
    "resolve",
    "resolves",
    "resolved",
)

PROJECT_METADATA_QUERY = """
query($owner: String!, $number: Int!, $fieldName: String!) {
  organization(login: $owner) {
    projectV2(number: $number) {
      id
      title
      field(name: $fieldName) {
        __typename
        ... on ProjectV2SingleSelectField {
          id
          name
          options {
            id
            name
          }
        }
      }
    }
  }
}
""".strip()

PROJECT_ITEMS_QUERY = """
query($owner: String!, $number: Int!, $fieldName: String!, $cursor: String) {
  organization(login: $owner) {
    projectV2(number: $number) {
      items(first: 100, after: $cursor) {
        pageInfo {
          hasNextPage
          endCursor
        }
        nodes {
          id
          isArchived
          fieldValueByName(name: $fieldName) {
            ... on ProjectV2ItemFieldSingleSelectValue {
              name
              optionId
            }
          }
          content {
            __typename
            ... on Issue {
              number
              state
              repository {
                nameWithOwner
              }
              timelineItems(last: 1, itemTypes: [CLOSED_EVENT]) {
                nodes {
                  ... on ClosedEvent {
                    closer {
                      __typename
                      ... on PullRequest {
                        number
                      }
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
""".strip()

PR_CLOSING_PAGE_QUERY = """
query($owner: String!, $repo: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      closingIssuesReferences(first: 50, after: $cursor) {
        pageInfo {
          hasNextPage
          endCursor
        }
        nodes {
          number
          repository {
            nameWithOwner
          }
        }
      }
    }
  }
}
""".strip()

UPDATE_STATUS_MUTATION = """
mutation($projectId: ID!, $itemId: ID!, $fieldId: ID!, $optionId: String!) {
  updateProjectV2ItemFieldValue(input: {
    projectId: $projectId
    itemId: $itemId
    fieldId: $fieldId
    value: { singleSelectOptionId: $optionId }
  }) {
    projectV2Item {
      id
    }
  }
}
""".strip()


class BoardError(Exception):
    """Unrecoverable configuration or GitHub API error."""


class MissingToken(Exception):
    """Raised when running in Actions or with an explicit empty BOARD_STATUS_TOKEN."""


@dataclass(frozen=True)
class Config:
    base: str
    head: str
    repo: Optional[str]
    project_owner: str
    project_number: int
    field_name: str
    target_status: str
    base_branch: str = DEFAULT_BASE_BRANCH
    max_prs: int = DEFAULT_MAX_PRS
    dry_run: bool = False


@dataclass(frozen=True)
class ProjectField:
    project_id: str
    project_title: str
    field_id: str
    field_name: str
    target_option_id: str
    target_option_name: str


@dataclass(frozen=True)
class BoardItem:
    item_id: str
    issue_number: int
    status_name: Optional[str]
    status_option_id: Optional[str]
    # Set only for a closed issue whose most recent close came from a PR.
    closed_by_pr: Optional[int] = None


@dataclass(frozen=True)
class PullRequestRef:
    number: int
    body: str
    merge_commit_sha: str


@dataclass(frozen=True)
class MovedIssue:
    issue_number: int
    pr_numbers: Tuple[int, ...]
    previous_status: str
    new_status: str


@dataclass(frozen=True)
class SkippedIssue:
    issue_number: int
    pr_numbers: Tuple[int, ...]
    reason: str


@dataclass(frozen=True)
class FailedIssue:
    issue_number: int
    pr_numbers: Tuple[int, ...]
    error: str


@dataclass(frozen=True)
class RangeResolution:
    usable: bool
    base_sha: Optional[str] = None
    head_sha: Optional[str] = None
    effective_base: Optional[str] = None
    commits: Tuple[str, ...] = ()
    warnings: Tuple[str, ...] = ()


def resolve_token(env: Optional[Dict[str, str]] = None) -> Optional[str]:
    """Return an explicit GH_TOKEN string, None for local gh auth, or raise MissingToken."""
    source = os.environ if env is None else env
    if "BOARD_STATUS_TOKEN" in source:
        token = source["BOARD_STATUS_TOKEN"].strip()
        if not token:
            raise MissingToken("BOARD_STATUS_TOKEN is not configured; skipping board status update.")
        return token
    if source.get("GITHUB_ACTIONS") == "true":
        token = source.get("GH_TOKEN", "").strip()
        if not token:
            raise MissingToken("BOARD_STATUS_TOKEN is not configured; skipping board status update.")
        return token
    return None


def parse_positive_int(raw: str, name: str) -> int:
    try:
        value = int(raw)
    except ValueError:
        raise BoardError(f"{name} must be a positive integer") from None
    if value <= 0:
        raise BoardError(f"{name} must be a positive integer")
    return value


def parse_repo_slug(raw: str) -> Tuple[str, str]:
    value = raw.strip()
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", value):
        raise BoardError(f"Invalid repository slug {raw!r}; expected OWNER/REPO")
    owner, repo = value.split("/", 1)
    return owner, repo


def repo_from_remote_url(url: str) -> Optional[str]:
    value = url.strip()
    match = re.fullmatch(
        r"(?:https?://github\.com/|ssh://git@github\.com/|git@github\.com:)"
        r"([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+?)(?:\.git)?/?",
        value,
    )
    return match.group(1) if match else None


def resolve_repo(
    explicit: Optional[str],
    *,
    env: Optional[Dict[str, str]] = None,
    runner: Optional[Callable[..., subprocess.CompletedProcess]] = None,
) -> Tuple[str, str]:
    run = subprocess.run if runner is None else runner
    source = os.environ if env is None else env
    candidate = (explicit or "").strip() or source.get("GITHUB_REPOSITORY", "").strip()
    if candidate:
        return parse_repo_slug(candidate)
    result = run(
        ["git", "remote", "get-url", "origin"],
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT,
    )
    if result.returncode == 0:
        slug = repo_from_remote_url(result.stdout)
        if slug:
            return parse_repo_slug(slug)
    raise BoardError("Could not determine GitHub repository; pass --repo OWNER/REPO or set GITHUB_REPOSITORY")


def strip_fenced_code_blocks(text: str) -> str:
    """Remove Markdown fenced code blocks (``` or ~~~) while preserving line structure."""
    output: List[str] = []
    fence_char: Optional[str] = None
    fence_len = 0
    for line in text.splitlines(keepends=True):
        stripped = line.rstrip("\r\n")
        if fence_char is None:
            opener = re.match(r"^ {0,3}(`{3,}|~{3,})(.*)$", stripped)
            if opener:
                marker = opener.group(1)
                info = opener.group(2)
                # Backtick code fences cannot contain backticks in the info string.
                if marker[0] != "`" or "`" not in info:
                    fence_char = marker[0]
                    fence_len = len(marker)
                    output.append("\n")
                    continue
            output.append(line)
        else:
            closer = re.match(rf"^ {{0,3}}{re.escape(fence_char)}{{{fence_len},}}[ \t]*$", stripped)
            if closer:
                fence_char = None
                fence_len = 0
            output.append("\n")
    return "".join(output)


def strip_inline_code(text: str) -> str:
    """Remove CommonMark inline code spans without crossing paragraph breaks."""
    out: List[str] = []
    index = 0
    length = len(text)
    while index < length:
        if text[index] != "`":
            out.append(text[index])
            index += 1
            continue
        run_end = index
        while run_end < length and text[run_end] == "`":
            run_end += 1
        tick_len = run_end - index

        # Search for a matching closing run of the exact same length before a blank line.
        para_break = re.search(r"\r?\n[ \t]*\r?\n", text[run_end:])
        limit = run_end + para_break.start() if para_break else length
        cursor = run_end
        closed_at: Optional[int] = None
        while cursor < limit:
            if text[cursor] != "`":
                cursor += 1
                continue
            close_end = cursor
            while close_end < limit and text[close_end] == "`":
                close_end += 1
            if close_end - cursor == tick_len:
                closed_at = close_end
                break
            cursor = close_end
        if closed_at is not None:
            out.append(" ")
            index = closed_at
        else:
            out.append(text[index:run_end])
            index = run_end
    return "".join(out)


def strip_markdown_non_prose(text: str) -> str:
    without_fences = strip_fenced_code_blocks(text)
    without_comments = re.sub(r"<!--.*?-->", " ", without_fences, flags=re.DOTALL)
    return strip_inline_code(without_comments)


def parse_closing_issues(body: str, owner: str, repo: str) -> Set[int]:
    """Return issue numbers in owner/repo referenced by closing keywords in body."""
    if not body:
        return set()
    prose = strip_markdown_non_prose(body)
    keywords = "|".join(CLOSING_KEYWORDS)
    owner_re = re.escape(owner)
    repo_re = re.escape(repo)
    # Optional colon or horizontal whitespace between keyword and reference.
    # Match #N, OWNER/REPO#N (for this repo only), or this repo's full issue URL.
    ref_pattern = (
        rf"(?:"
        rf"#(?P<short>[1-9]\d*)(?![A-Za-z0-9_])"
        rf"|{owner_re}/{repo_re}#(?P<qualified>[1-9]\d*)(?![A-Za-z0-9_])"
        rf"|https?://(?:www\.)?github\.com/{owner_re}/{repo_re}/issues/"
        rf"(?P<url>[1-9]\d*)(?:/(?![A-Za-z0-9_/-])|(?=[#?])|(?![A-Za-z0-9_/-]))"
        rf")"
    )
    pattern = re.compile(
        rf"(?<![A-Za-z0-9_-])(?:{keywords})(?::[ \t]*|[ \t]+){ref_pattern}",
        re.IGNORECASE,
    )
    issues: Set[int] = set()
    for match in pattern.finditer(prose):
        number = match.group("short") or match.group("qualified") or match.group("url")
        if number:
            issues.add(int(number))
    return issues


def resolve_commit(
    rev: str,
    *,
    runner: Optional[Callable[..., subprocess.CompletedProcess]] = None,
) -> Optional[str]:
    run = subprocess.run if runner is None else runner
    cleaned = rev.strip()
    if not cleaned or cleaned.startswith("-"):
        return None
    result = run(
        ["git", "rev-parse", "--verify", "--quiet", f"{cleaned}^{{commit}}"],
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT,
    )
    if result.returncode != 0:
        return None
    full = result.stdout.strip()
    if not re.fullmatch(r"[0-9a-f]{40}", full):
        return None
    return full


def resolve_commit_range(
    base: str,
    head: str,
    *,
    runner: Optional[Callable[..., subprocess.CompletedProcess]] = None,
) -> RangeResolution:
    run = subprocess.run if runner is None else runner
    base_raw = base.strip()
    head_raw = head.strip()
    if not base_raw:
        return RangeResolution(
            usable=False,
            warnings=("Base commit is empty; skipping board status update.",),
        )
    if not head_raw:
        return RangeResolution(
            usable=False,
            warnings=("Head commit is empty; skipping board status update.",),
        )
    head_sha = resolve_commit(head_raw, runner=run)
    if not head_sha:
        return RangeResolution(
            usable=False,
            warnings=(f"Cannot resolve head commit {head_raw!r}; skipping board status update.",),
        )
    base_sha = resolve_commit(base_raw, runner=run)
    if not base_sha:
        return RangeResolution(
            usable=False,
            warnings=(f"Cannot resolve base commit {base_raw!r}; skipping board status update.",),
        )
    if base_sha == head_sha:
        return RangeResolution(
            usable=True,
            base_sha=base_sha,
            head_sha=head_sha,
            effective_base=base_sha,
            commits=(),
        )

    warnings: List[str] = []
    ancestor = run(
        ["git", "merge-base", "--is-ancestor", base_sha, head_sha],
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT,
    )
    if ancestor.returncode == 0:
        effective_base = base_sha
    elif ancestor.returncode == 1:
        merge = run(
            ["git", "merge-base", base_sha, head_sha],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT,
        )
        merge_base = merge.stdout.strip()
        if merge.returncode != 0 or not re.fullmatch(r"[0-9a-f]{40}", merge_base):
            return RangeResolution(
                usable=False,
                base_sha=base_sha,
                head_sha=head_sha,
                warnings=(
                    f"Base commit {base_sha[:12]} and head {head_sha[:12]} have no common ancestor; "
                    "skipping board status update.",
                ),
            )
        if merge_base == head_sha:
            return RangeResolution(
                usable=False,
                base_sha=base_sha,
                head_sha=head_sha,
                effective_base=merge_base,
                warnings=(
                    f"Base commit {base_sha[:12]} is not an ancestor of head {head_sha[:12]}; "
                    "merge base equals head (rollback or older target), skipping board status update.",
                ),
            )
        warnings.append(
            f"Base commit {base_sha[:12]} is not an ancestor of head {head_sha[:12]}; "
            f"using merge base {merge_base[:12]}."
        )
        effective_base = merge_base
    else:
        return RangeResolution(
            usable=False,
            base_sha=base_sha,
            head_sha=head_sha,
            warnings=(
                f"Failed to compare base commit {base_sha[:12]} with head {head_sha[:12]}; "
                "skipping board status update.",
            ),
        )

    rev_list = run(
        ["git", "rev-list", "--first-parent", f"{effective_base}..{head_sha}"],
        capture_output=True,
        text=True,
        timeout=SUBPROCESS_TIMEOUT,
    )
    if rev_list.returncode != 0:
        return RangeResolution(
            usable=False,
            base_sha=base_sha,
            head_sha=head_sha,
            effective_base=effective_base,
            warnings=(
                f"Failed to list first-parent commits in {effective_base[:12]}..{head_sha[:12]}; "
                "skipping board status update.",
            ),
        )
    commits = tuple(line.strip() for line in rev_list.stdout.splitlines() if line.strip())
    return RangeResolution(
        usable=True,
        base_sha=base_sha,
        head_sha=head_sha,
        effective_base=effective_base,
        commits=commits,
        warnings=tuple(warnings),
    )


class GitHubClient:
    """Thin wrapper around the gh CLI for REST reads and GraphQL queries/mutations."""

    def __init__(
        self,
        *,
        token: Optional[str] = None,
        env: Optional[Dict[str, str]] = None,
        runner: Optional[Callable[..., subprocess.CompletedProcess]] = None,
    ) -> None:
        self.token = token
        self.env = env
        self.runner = subprocess.run if runner is None else runner

    def _child_env(self) -> Dict[str, str]:
        child = (os.environ if self.env is None else self.env).copy()
        child.pop("BOARD_STATUS_TOKEN", None)
        if self.token is not None:
            child.pop("GITHUB_TOKEN", None)
            child["GH_TOKEN"] = self.token
        return child

    def _redact(self, text: str) -> str:
        if self.token:
            return text.replace(self.token, "***")
        return text

    def rest_pages(self, endpoint: str) -> List[Dict[str, Any]]:
        try:
            result = self.runner(
                ["gh", "api", "--paginate", "--slurp", endpoint],
                capture_output=True,
                text=True,
                env=self._child_env(),
                timeout=SUBPROCESS_TIMEOUT,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            raise BoardError(f"gh api {endpoint} failed: {type(exc).__name__}") from None
        if result.returncode != 0:
            detail = self._redact(" ".join((result.stderr or result.stdout).strip().splitlines()))
            raise BoardError(f"gh api {endpoint} failed: {detail or f'exit {result.returncode}'}")
        try:
            parsed = json.loads(result.stdout or "[]")
        except ValueError:
            raise BoardError(f"gh api {endpoint} returned invalid JSON") from None
        if not isinstance(parsed, list):
            raise BoardError(f"gh api {endpoint} returned unexpected payload")
        items: List[Dict[str, Any]] = []
        for entry in parsed:
            if isinstance(entry, list):
                items.extend(row for row in entry if isinstance(row, dict))
            elif isinstance(entry, dict):
                items.append(entry)
        return items

    def graphql(self, query: str, variables: Dict[str, Any]) -> Dict[str, Any]:
        payload = json.dumps({"query": query, "variables": variables})
        try:
            result = self.runner(
                ["gh", "api", "graphql", "--input", "-"],
                input=payload,
                capture_output=True,
                text=True,
                env=self._child_env(),
                timeout=SUBPROCESS_TIMEOUT,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            raise BoardError(f"gh api graphql failed: {type(exc).__name__}") from None
        parsed: Any = None
        if result.stdout and result.stdout.strip():
            try:
                parsed = json.loads(result.stdout)
            except ValueError:
                parsed = None
        if isinstance(parsed, dict) and parsed.get("errors"):
            messages = [
                self._redact(str(err.get("message", err)) if isinstance(err, dict) else str(err))
                for err in parsed["errors"]
            ]
            raise BoardError("GraphQL error: " + "; ".join(messages))
        if result.returncode != 0:
            detail = self._redact(" ".join((result.stderr or result.stdout).strip().splitlines()))
            raise BoardError(f"gh api graphql failed: {detail or f'exit {result.returncode}'}")
        if not isinstance(parsed, dict) or not isinstance(parsed.get("data"), dict):
            raise BoardError("gh api graphql returned an unexpected response")
        return parsed["data"]


def collect_merged_prs(
    client: GitHubClient,
    owner: str,
    repo: str,
    commits: Sequence[str],
    *,
    base_branch: str = DEFAULT_BASE_BRANCH,
    max_prs: int = DEFAULT_MAX_PRS,
) -> Tuple[List[PullRequestRef], List[str]]:
    prs: List[PullRequestRef] = []
    seen: Set[int] = set()
    warnings: List[str] = []
    max_commits = max(max_prs * 5, 500)

    for index, sha in enumerate(commits):
        if index >= max_commits:
            warnings.append(
                f"Reached commit scan cap ({max_commits}); remaining commits in range were skipped."
            )
            break
        pulls = client.rest_pages(f"repos/{owner}/{repo}/commits/{sha}/pulls?per_page=100")
        cap_reached = False
        for pr in pulls:
            if not pr.get("merged_at"):
                continue
            base_ref = (pr.get("base") or {}).get("ref")
            if base_ref != base_branch:
                continue
            if pr.get("merge_commit_sha") != sha:
                continue
            number = pr.get("number")
            if not isinstance(number, int) or isinstance(number, bool) or number <= 0:
                continue
            if number in seen:
                continue
            if len(prs) >= max_prs:
                cap_reached = True
                break
            seen.add(number)
            prs.append(
                PullRequestRef(
                    number=number,
                    body=pr.get("body") if isinstance(pr.get("body"), str) else "",
                    merge_commit_sha=sha,
                )
            )
        if cap_reached:
            warnings.append(
                f"Reached PR cap ({max_prs}); remaining PRs in range were skipped."
            )
            break
    return prs, warnings


def _extract_graphql_closing_issues(nodes: Iterable[Any], repo_full_lower: str) -> Set[int]:
    issues: Set[int] = set()
    for node in nodes:
        if not isinstance(node, dict):
            continue
        ref_repo = ((node.get("repository") or {}).get("nameWithOwner") or "").lower()
        if ref_repo != repo_full_lower:
            continue
        number = node.get("number")
        if isinstance(number, int) and not isinstance(number, bool) and number > 0:
            issues.add(number)
    return issues


def collect_closing_issues(
    client: GitHubClient,
    owner: str,
    repo: str,
    prs: Sequence[PullRequestRef],
) -> Dict[int, List[int]]:
    """Map issue number -> list of PR numbers closing it (GraphQL union PR body)."""
    if not prs:
        return {}
    repo_full_lower = f"{owner}/{repo}".lower()
    issue_to_prs: Dict[int, List[int]] = {}

    for start in range(0, len(prs), PR_GRAPHQL_BATCH_SIZE):
        batch = prs[start:start + PR_GRAPHQL_BATCH_SIZE]
        fragments = []
        for idx, pr in enumerate(batch):
            fragments.append(
                f"pr_{idx}: pullRequest(number: {pr.number}) {{\n"
                "  number\n"
                "  body\n"
                "  closingIssuesReferences(first: 50) {\n"
                "    pageInfo { hasNextPage endCursor }\n"
                "    nodes { number repository { nameWithOwner } }\n"
                "  }\n"
                "}"
            )
        query = (
            "query($owner: String!, $repo: String!) {\n"
            "  repository(owner: $owner, name: $repo) {\n"
            + "\n".join(fragments)
            + "\n  }\n}"
        )
        data = client.graphql(query, {"owner": owner, "repo": repo})
        repo_data = data.get("repository") or {}

        for idx, pr in enumerate(batch):
            node = repo_data.get(f"pr_{idx}") or {}
            closing = node.get("closingIssuesReferences") or {}
            issues = _extract_graphql_closing_issues(closing.get("nodes") or [], repo_full_lower)

            page_info = closing.get("pageInfo") or {}
            cursor = page_info.get("endCursor")
            pages = 1
            while page_info.get("hasNextPage") and cursor and pages < MAX_PROJECT_PAGES:
                extra = client.graphql(
                    PR_CLOSING_PAGE_QUERY,
                    {"owner": owner, "repo": repo, "number": pr.number, "cursor": cursor},
                )
                extra_closing = (
                    ((extra.get("repository") or {}).get("pullRequest") or {}).get("closingIssuesReferences")
                    or {}
                )
                issues.update(
                    _extract_graphql_closing_issues(extra_closing.get("nodes") or [], repo_full_lower)
                )
                page_info = extra_closing.get("pageInfo") or {}
                cursor = page_info.get("endCursor")
                pages += 1

            body = node.get("body") if isinstance(node.get("body"), str) else pr.body
            issues.update(parse_closing_issues(body, owner, repo))

            for issue_num in sorted(issues):
                pr_list = issue_to_prs.setdefault(issue_num, [])
                if pr.number not in pr_list:
                    pr_list.append(pr.number)

    return issue_to_prs


def lookup_project_field(
    client: GitHubClient,
    project_owner: str,
    project_number: int,
    field_name: str,
    target_status: str,
) -> ProjectField:
    data = client.graphql(
        PROJECT_METADATA_QUERY,
        {"owner": project_owner, "number": project_number, "fieldName": field_name},
    )
    project = (data.get("organization") or {}).get("projectV2")
    if not isinstance(project, dict) or not project.get("id"):
        raise BoardError(f"Organization project {project_owner}#{project_number} was not found")
    field = project.get("field")
    if not isinstance(field, dict) or field.get("__typename") != "ProjectV2SingleSelectField" or not field.get("id"):
        raise BoardError(
            f"Single-select field {field_name!r} was not found on project {project_owner}#{project_number}"
        )
    options = field.get("options") or []
    target_option_id = None
    available: List[str] = []
    for option in options:
        if not isinstance(option, dict):
            continue
        name = option.get("name")
        if isinstance(name, str):
            available.append(name)
            if name == target_status and isinstance(option.get("id"), str) and option["id"]:
                target_option_id = option["id"]
    if not target_option_id:
        opts = ", ".join(available) or "none"
        raise BoardError(
            f"Option {target_status!r} was not found in field {field_name!r} "
            f"on {project_owner}#{project_number} (available: {opts})"
        )
    return ProjectField(
        project_id=project["id"],
        project_title=str(project.get("title") or f"#{project_number}"),
        field_id=field["id"],
        field_name=str(field.get("name") or field_name),
        target_option_id=target_option_id,
        target_option_name=target_status,
    )


def closing_pr_number(content: Dict[str, Any]) -> Optional[int]:
    """Return the PR that made the latest close of a still-closed issue."""
    if content.get("state") != "CLOSED":
        return None
    timeline = content.get("timelineItems")
    nodes = timeline.get("nodes") if isinstance(timeline, dict) else None
    if not isinstance(nodes, list) or not nodes:
        return None
    last = nodes[-1]
    closer = last.get("closer") if isinstance(last, dict) else None
    if not isinstance(closer, dict) or closer.get("__typename") != "PullRequest":
        return None
    number = closer.get("number")
    if not isinstance(number, int) or isinstance(number, bool) or number <= 0:
        return None
    return number


def fetch_project_items(
    client: GitHubClient,
    project_owner: str,
    project_number: int,
    field_name: str,
    repo_full_name: str,
) -> Dict[int, BoardItem]:
    repo_full_lower = repo_full_name.lower()
    items_by_issue: Dict[int, BoardItem] = {}
    cursor: Optional[str] = None
    for _ in range(MAX_PROJECT_PAGES):
        data = client.graphql(
            PROJECT_ITEMS_QUERY,
            {
                "owner": project_owner,
                "number": project_number,
                "fieldName": field_name,
                "cursor": cursor,
            },
        )
        project = (data.get("organization") or {}).get("projectV2")
        if not isinstance(project, dict):
            raise BoardError(f"Organization project {project_owner}#{project_number} was not found")
        connection = project.get("items") or {}
        for node in connection.get("nodes") or []:
            if not isinstance(node, dict) or node.get("isArchived"):
                continue
            item_id = node.get("id")
            content = node.get("content")
            if not isinstance(item_id, str) or not item_id or not isinstance(content, dict):
                continue
            if content.get("__typename") != "Issue":
                continue
            item_repo = ((content.get("repository") or {}).get("nameWithOwner") or "").lower()
            if item_repo != repo_full_lower:
                continue
            issue_number = content.get("number")
            if not isinstance(issue_number, int) or isinstance(issue_number, bool) or issue_number <= 0:
                continue
            field_value = node.get("fieldValueByName") or {}
            status_name = field_value.get("name") if isinstance(field_value, dict) else None
            status_option_id = field_value.get("optionId") if isinstance(field_value, dict) else None
            items_by_issue[issue_number] = BoardItem(
                item_id=item_id,
                issue_number=issue_number,
                status_name=status_name if isinstance(status_name, str) and status_name else None,
                status_option_id=status_option_id if isinstance(status_option_id, str) and status_option_id else None,
                closed_by_pr=closing_pr_number(content),
            )
        page_info = connection.get("pageInfo") or {}
        if not page_info.get("hasNextPage"):
            break
        next_cursor = page_info.get("endCursor")
        if not isinstance(next_cursor, str) or not next_cursor or next_cursor == cursor:
            break
        cursor = next_cursor
    return items_by_issue


def update_item_status(client: GitHubClient, project: ProjectField, item_id: str) -> None:
    data = client.graphql(
        UPDATE_STATUS_MUTATION,
        {
            "projectId": project.project_id,
            "itemId": item_id,
            "fieldId": project.field_id,
            "optionId": project.target_option_id,
        },
    )
    updated = (data.get("updateProjectV2ItemFieldValue") or {}).get("projectV2Item")
    if not isinstance(updated, dict) or not updated.get("id"):
        raise BoardError(f"Status update for board item {item_id} returned no item ID")


def format_pr_list(pr_numbers: Sequence[int]) -> str:
    return ", ".join(f"#{n}" for n in pr_numbers)


def format_summary(
    *,
    config: Config,
    range_info: RangeResolution,
    prs_count: int,
    project: Optional[ProjectField],
    moved: Sequence[MovedIssue],
    skipped: Sequence[SkippedIssue],
    failed: Sequence[FailedIssue],
    warnings: Sequence[str],
) -> str:
    heading = "### Board Status Update (dry-run)" if config.dry_run else "### Board Status Update"
    lines = [heading, ""]
    if range_info.effective_base and range_info.head_sha:
        commit_word = "commit" if len(range_info.commits) == 1 else "commits"
        pr_word = "PR" if prs_count == 1 else "PRs"
        lines.append(
            f"- Range: `{range_info.effective_base[:12]}..{range_info.head_sha[:12]}` "
            f"({len(range_info.commits)} first-parent {commit_word}, {prs_count} merged {pr_word} into `{config.base_branch}`)"
        )
    if project is not None:
        lines.append(
            f"- Project: `{config.project_owner}` #{config.project_number} ({project.project_title}), "
            f"field `{project.field_name}` -> `{project.target_option_name}`"
        )
    for warning in warnings:
        lines.append(f"- Warning: {warning}")

    if not moved and not skipped and not failed:
        if range_info.usable:
            lines.append("- No closing issues found in merged PRs.")
        return "\n".join(lines)

    moved_label = "Would move (dry-run)" if config.dry_run else "Moved"
    counts = f"- {moved_label}: {len(moved)} | Skipped: {len(skipped)}"
    if failed:
        counts += f" | Failed: {len(failed)}"
    lines.append(counts)

    if moved:
        lines.extend(["", f"#### {moved_label}"])
        for entry in moved:
            lines.append(
                f"- `#{entry.issue_number}` (PR {format_pr_list(entry.pr_numbers)}): "
                f"`{entry.previous_status}` -> `{entry.new_status}`"
            )
    if skipped:
        lines.extend(["", "#### Skipped"])
        for entry in skipped:
            lines.append(
                f"- `#{entry.issue_number}` (PR {format_pr_list(entry.pr_numbers)}): {entry.reason}"
            )
    if failed:
        lines.extend(["", "#### Failed"])
        for entry in failed:
            lines.append(
                f"- `#{entry.issue_number}` (PR {format_pr_list(entry.pr_numbers)}): {entry.error}"
            )
    return "\n".join(lines)


def write_step_summary(text: str, *, env: Optional[Dict[str, str]] = None) -> None:
    source = os.environ if env is None else env
    summary_path = source.get("GITHUB_STEP_SUMMARY", "").strip()
    if summary_path:
        with Path(summary_path).open("a", encoding="utf-8") as handle:
            handle.write(text.rstrip("\n") + "\n\n")


def run_update(
    config: Config,
    *,
    env: Optional[Dict[str, str]] = None,
    runner: Optional[Callable[..., subprocess.CompletedProcess]] = None,
) -> int:
    run = subprocess.run if runner is None else runner
    source = os.environ if env is None else env
    try:
        token = resolve_token(source)
    except MissingToken as notice:
        print(f"::notice::{notice}")
        write_step_summary(f"### Board Status Update\n\n- Skipped: {notice}", env=source)
        return 0

    range_info = resolve_commit_range(config.base, config.head, runner=run)
    warnings: List[str] = list(range_info.warnings)
    if not range_info.usable:
        for warning in warnings:
            print(f"::warning::{warning}")
        summary = format_summary(
            config=config,
            range_info=range_info,
            prs_count=0,
            project=None,
            moved=(),
            skipped=(),
            failed=(),
            warnings=warnings,
        )
        print(summary)
        write_step_summary(summary, env=source)
        return 0

    if not range_info.commits:
        for warning in warnings:
            print(f"::warning::{warning}")
        summary = format_summary(
            config=config,
            range_info=range_info,
            prs_count=0,
            project=None,
            moved=(),
            skipped=(),
            failed=(),
            warnings=warnings,
        )
        print(summary)
        write_step_summary(summary, env=source)
        return 0

    owner, repo = resolve_repo(config.repo, env=source, runner=run)
    repo_full = f"{owner}/{repo}"
    client = GitHubClient(token=token, env=source, runner=run)

    prs, pr_warnings = collect_merged_prs(
        client,
        owner,
        repo,
        range_info.commits,
        base_branch=config.base_branch,
        max_prs=config.max_prs,
    )
    warnings.extend(pr_warnings)

    issue_to_prs = collect_closing_issues(client, owner, repo, prs)
    project = lookup_project_field(
        client,
        config.project_owner,
        config.project_number,
        config.field_name,
        config.target_status,
    )

    items_by_issue: Dict[int, BoardItem] = {}
    if issue_to_prs:
        items_by_issue = fetch_project_items(
            client,
            config.project_owner,
            config.project_number,
            project.field_name,
            repo_full,
        )

    moved: List[MovedIssue] = []
    skipped: List[SkippedIssue] = []
    failed: List[FailedIssue] = []

    for issue_num in sorted(issue_to_prs):
        pr_nums = tuple(issue_to_prs[issue_num])
        item = items_by_issue.get(issue_num)
        if item is None:
            skipped.append(SkippedIssue(issue_num, pr_nums, "not on board"))
            continue
        if (
            item.status_option_id == project.target_option_id
            or item.status_name == project.target_option_name
        ):
            skipped.append(SkippedIssue(issue_num, pr_nums, f"already {project.target_option_name}"))
            continue
        closed_in_range = (
            item.status_name == CLOSED_STATUS
            and item.closed_by_pr is not None
            and item.closed_by_pr in pr_nums
        )
        if item.status_name is None or item.status_name in ELIGIBLE_STATUSES or closed_in_range:
            previous_label = item.status_name if item.status_name is not None else "(unset)"
            if closed_in_range:
                previous_label = f"{CLOSED_STATUS} (closed by #{item.closed_by_pr})"
            if config.dry_run:
                moved.append(MovedIssue(issue_num, pr_nums, previous_label, project.target_option_name))
            else:
                try:
                    update_item_status(client, project, item.item_id)
                except BoardError as exc:
                    failed.append(FailedIssue(issue_num, pr_nums, str(exc)))
                else:
                    moved.append(MovedIssue(issue_num, pr_nums, previous_label, project.target_option_name))
        else:
            skipped.append(SkippedIssue(issue_num, pr_nums, f"status is {item.status_name}"))

    for warning in warnings:
        print(f"::warning::{warning}")
    for entry in failed:
        print(f"::error::Failed to update #{entry.issue_number}: {entry.error}")

    summary = format_summary(
        config=config,
        range_info=range_info,
        prs_count=len(prs),
        project=project,
        moved=moved,
        skipped=skipped,
        failed=failed,
        warnings=warnings,
    )
    print(summary)
    write_step_summary(summary, env=source)
    return 1 if failed else 0


def build_config(args: argparse.Namespace, env: Optional[Dict[str, str]] = None) -> Config:
    source = os.environ if env is None else env
    project_owner = (
        (args.project_owner or "").strip()
        or source.get("BOARD_PROJECT_OWNER", "").strip()
        or DEFAULT_PROJECT_OWNER
    )
    raw_number = (
        str(args.project_number)
        if args.project_number is not None
        else source.get("BOARD_PROJECT_NUMBER", "").strip()
    )
    project_number = (
        parse_positive_int(raw_number, "BOARD_PROJECT_NUMBER")
        if raw_number
        else DEFAULT_PROJECT_NUMBER
    )
    field_name = (
        (args.field or "").strip()
        or source.get("BOARD_STATUS_FIELD", "").strip()
        or DEFAULT_STATUS_FIELD
    )
    target_status = (
        (args.option or "").strip()
        or source.get("BOARD_TARGET_STATUS", "").strip()
        or DEFAULT_TARGET_STATUS
    )
    raw_max_prs = (
        str(args.max_prs)
        if args.max_prs is not None
        else source.get("BOARD_STATUS_MAX_PRS", "").strip()
    )
    max_prs = (
        parse_positive_int(raw_max_prs, "BOARD_STATUS_MAX_PRS")
        if raw_max_prs
        else DEFAULT_MAX_PRS
    )
    base = args.base if args.base is not None else source.get("PREVIOUS_COMMIT", "")
    head = args.head if args.head is not None else (source.get("GITHUB_SHA") or "HEAD")
    return Config(
        base=base,
        head=head,
        repo=args.repo,
        project_owner=project_owner,
        project_number=project_number,
        field_name=field_name,
        target_status=target_status,
        max_prs=max_prs,
        dry_run=args.dry_run,
    )


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", help="Base commit SHA or ref (defaults to PREVIOUS_COMMIT).")
    parser.add_argument("--head", help="Head commit SHA or ref (defaults to GITHUB_SHA or HEAD).")
    parser.add_argument("--repo", help="GitHub repository OWNER/REPO (defaults to GITHUB_REPOSITORY or origin).")
    parser.add_argument("--project-owner", help="GitHub organization login (env: BOARD_PROJECT_OWNER).")
    parser.add_argument("--project-number", type=int, help="Organization project number (env: BOARD_PROJECT_NUMBER).")
    parser.add_argument("--field", help="Single-select field name (env: BOARD_STATUS_FIELD).")
    parser.add_argument("--option", help="Target option name (env: BOARD_TARGET_STATUS).")
    parser.add_argument("--max-prs", type=int, help="Maximum merged PRs to inspect (env: BOARD_STATUS_MAX_PRS).")
    parser.add_argument("--dry-run", action="store_true", help="Read everything and print the plan without writing.")
    return parser.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    try:
        args = parse_args(argv)
        config = build_config(args)
        return run_update(config)
    except BoardError as exc:
        print(f"::error::{exc}")
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
