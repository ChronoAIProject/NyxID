import io
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

import board_status as bs
from workflow_test_helpers import USES_WITH_TAG, load_workflow_with_action_tags


OWNER = "ChronoAIProject"
REPO = "NyxID"
REPO_FULL = f"{OWNER}/{REPO}"


def make_git_repo():
    tempdir = tempfile.TemporaryDirectory()
    repo = tempdir.name
    subprocess.run(["git", "init", "--bare", "--quiet", repo], check=True)

    def git(*args):
        return subprocess.check_output(
            ["git", "--git-dir", repo, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", *args],
            input="",
            text=True,
        ).strip()

    tree = git("mktree")
    c0 = git("commit-tree", tree, "-m", "initial")
    c1 = git("commit-tree", tree, "-p", c0, "-m", "pr 101")
    # Feature branch commit merged as second parent of c2.
    feature = git("commit-tree", tree, "-p", c1, "-m", "feature commit on second parent")
    c2 = git("commit-tree", tree, "-p", c1, "-p", feature, "-m", "merge pr 102")
    c3 = git("commit-tree", tree, "-p", c2, "-m", "pr 103")
    diverged = git("commit-tree", tree, "-p", c1, "-m", "manual staging deploy branch")
    unrelated = git("commit-tree", tree, "-m", "orphan history")
    return tempdir, {
        "repo": repo,
        "c0": c0,
        "c1": c1,
        "feature": feature,
        "c2": c2,
        "c3": c3,
        "diverged": diverged,
        "unrelated": unrelated,
    }


class FakeGitHub:
    """In-memory mock for `gh api` calls, routing real `git` calls to a temp repo."""

    def __init__(self, git_dir, *, project_owner=OWNER, project_number=10, field_name="Status", target_option="Stage Review"):
        self.git_dir = git_dir
        self.project_owner = project_owner
        self.project_number = project_number
        self.field_name = field_name
        self.project_id = "PVT_mock_project"
        self.project_title = "NyxID Launch Readiness"
        self.field_id = "PVTSSF_mock_status"
        self.options = [
            {"id": "opt_todo", "name": "Todo"},
            {"id": "opt_in_progress", "name": "In Progress"},
            {"id": "opt_stage_review", "name": "Stage Review"},
            {"id": "opt_release_ready", "name": "Release Ready"},
            {"id": "opt_prod_review", "name": "Prod Review"},
            {"id": "opt_done", "name": "Done"},
        ]
        if all(opt["name"] != target_option for opt in self.options):
            self.options.append({"id": "opt_custom", "name": target_option})
        self.commit_pulls = {}
        self.pr_details = {}
        self.board_pages = [[]]
        self.item_status = {}
        self.calls = []
        self.mutations = []
        self.gh_envs = []
        self.fail_item_ids = set()
        self.missing_project = False
        self.missing_field = False

    def set_items(self, *pages):
        self.board_pages = list(pages)
        self.item_status = {}
        for page in self.board_pages:
            for node in page:
                if node.get("id"):
                    fv = node.get("fieldValueByName") or {}
                    self.item_status[node["id"]] = (fv.get("name"), fv.get("optionId"))

    def make_item(
        self,
        item_id,
        issue_number,
        status_name=None,
        *,
        repo=REPO_FULL,
        typename="Issue",
        archived=False,
        state="OPEN",
        closed_by=None,
    ):
        option_id = None
        if status_name is not None:
            for opt in self.options:
                if opt["name"] == status_name:
                    option_id = opt["id"]
                    break
            if option_id is None:
                option_id = "opt_other"
        field_value = {"name": status_name, "optionId": option_id} if status_name is not None else None
        content = {"__typename": typename}
        if typename == "Issue":
            content.update({"number": issue_number, "state": state, "repository": {"nameWithOwner": repo}})
            # closed_by: a PR number, "commit", or None for no close event.
            if closed_by is None:
                nodes = []
            elif closed_by == "commit":
                nodes = [{"closer": {"__typename": "Commit"}}]
            else:
                nodes = [{"closer": {"__typename": "PullRequest", "number": closed_by}}]
            content["timelineItems"] = {"nodes": nodes}
        elif typename == "PullRequest":
            content.update({"number": issue_number, "repository": {"nameWithOwner": repo}})
        return {
            "id": item_id,
            "isArchived": archived,
            "fieldValueByName": field_value,
            "content": content,
        }

    def run(self, cmd, **kwargs):
        if cmd[0] == "git":
            env = (kwargs.get("env") or os.environ).copy()
            env["GIT_DIR"] = self.git_dir
            kwargs["env"] = env
            return subprocess.run(cmd, **kwargs)

        assert cmd[0] == "gh", f"unexpected subprocess: {cmd}"
        self.gh_envs.append(dict(kwargs.get("env") or {}))
        self.calls.append((cmd, kwargs.get("input")))

        if cmd[:3] == ["gh", "api", "--paginate"]:
            endpoint = cmd[-1]
            match = re.fullmatch(r"repos/[^/]+/[^/]+/commits/([0-9a-f]{40})/pulls\?per_page=100", endpoint)
            assert match, f"unexpected REST endpoint: {endpoint}"
            sha = match.group(1)
            pulls = self.commit_pulls.get(sha, [])
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps([pulls]), stderr="")

        if cmd[:3] == ["gh", "api", "graphql"]:
            payload = json.loads(kwargs["input"])
            query = payload["query"]
            variables = payload["variables"]
            return self._handle_graphql(cmd, query, variables)

        raise AssertionError(f"unexpected gh invocation: {cmd}")

    def _handle_graphql(self, cmd, query, variables):
        if "updateProjectV2ItemFieldValue" in query:
            self.mutations.append(dict(variables))
            item_id = variables["itemId"]
            if item_id in self.fail_item_ids:
                body = {"errors": [{"message": f"failed to mutate {item_id}"}]}
                return subprocess.CompletedProcess(cmd, 1, stdout=json.dumps(body), stderr="")
            option_name = next((o["name"] for o in self.options if o["id"] == variables["optionId"]), None)
            self.item_status[item_id] = (option_name, variables["optionId"])
            for page in self.board_pages:
                for node in page:
                    if node.get("id") == item_id:
                        node["fieldValueByName"] = {"name": option_name, "optionId": variables["optionId"]}
            body = {"data": {"updateProjectV2ItemFieldValue": {"projectV2Item": {"id": item_id}}}}
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(body), stderr="")

        if "field(name: $fieldName)" in query:
            if (
                self.missing_project
                or variables["owner"] != self.project_owner
                or variables["number"] != self.project_number
            ):
                body = {"data": {"organization": {"projectV2": None}}}
                return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(body), stderr="")
            if self.missing_field or variables["fieldName"] != self.field_name:
                field = None
            else:
                field = {
                    "__typename": "ProjectV2SingleSelectField",
                    "id": self.field_id,
                    "name": self.field_name,
                    "options": self.options,
                }
            body = {
                "data": {
                    "organization": {
                        "projectV2": {
                            "id": self.project_id,
                            "title": self.project_title,
                            "field": field,
                        }
                    }
                }
            }
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(body), stderr="")

        if "items(first: 100, after: $cursor)" in query:
            cursor = variables.get("cursor")
            page_idx = 0 if cursor is None else int(cursor.removeprefix("page_"))
            nodes = self.board_pages[page_idx] if page_idx < len(self.board_pages) else []
            has_next = page_idx + 1 < len(self.board_pages)
            next_cursor = f"page_{page_idx + 1}" if has_next else None
            body = {
                "data": {
                    "organization": {
                        "projectV2": {
                            "items": {
                                "pageInfo": {"hasNextPage": has_next, "endCursor": next_cursor},
                                "nodes": nodes,
                            }
                        }
                    }
                }
            }
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(body), stderr="")

        if "pullRequest(number: $number)" in query:
            number = variables["number"]
            cursor = variables.get("cursor")
            detail = self.pr_details[number]
            pages = detail["closing_pages"]
            page_idx = int(cursor.removeprefix("prpage_"))
            has_next = page_idx + 1 < len(pages)
            body = {
                "data": {
                    "repository": {
                        "pullRequest": {
                            "closingIssuesReferences": {
                                "pageInfo": {
                                    "hasNextPage": has_next,
                                    "endCursor": f"prpage_{page_idx + 1}" if has_next else None,
                                },
                                "nodes": pages[page_idx],
                            }
                        }
                    }
                }
            }
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(body), stderr="")

        if "closingIssuesReferences(first: 50)" in query:
            repo_data = {}
            for alias, pr_num in re.findall(r"(pr_\d+): pullRequest\(number: (\d+)\)", query):
                detail = self.pr_details.get(int(pr_num), {"body": "", "closing_pages": [[]]})
                pages = detail.get("closing_pages", [[]])
                has_next = len(pages) > 1
                repo_data[alias] = {
                    "number": int(pr_num),
                    "body": detail.get("body", ""),
                    "closingIssuesReferences": {
                        "pageInfo": {
                            "hasNextPage": has_next,
                            "endCursor": "prpage_1" if has_next else None,
                        },
                        "nodes": pages[0] if pages else [],
                    },
                }
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps({"data": {"repository": repo_data}}), stderr="")

        raise AssertionError(f"unhandled GraphQL query: {query}")


class KeywordParsingTests(unittest.TestCase):
    def parse(self, body):
        return bs.parse_closing_issues(body, OWNER, REPO)

    def test_all_closing_keywords_case_and_optional_colon(self):
        body = "\n".join([
            "close #1",
            "Closes #2",
            "CLOSED #3",
            "fix: #4",
            "Fixes:#5",
            "FiXeD:   #6",
            "resolve\t#7",
            "Resolves #8.",
            "(resolved #9), and closes #10;",
            "**Fixes #11**",
        ])
        self.assertEqual(self.parse(body), {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11})

    def test_full_issue_urls_and_same_repo_qualified_shorthand(self):
        body = "\n".join([
            f"Closes https://github.com/{OWNER}/{REPO}/issues/20",
            f"Fixes: https://github.com/{OWNER.lower()}/{REPO.lower()}/issues/21/",
            f"Resolves http://github.com/{OWNER}/{REPO}/issues/22#issuecomment-55",
            f"Fixed https://www.github.com/{OWNER}/{REPO}/issues/23?tab=1",
            f"(Closes https://github.com/{OWNER}/{REPO}/issues/24).",
            f"Closes {OWNER}/{REPO}#25",
            f"fixes: {OWNER.lower()}/{REPO.lower()}#26",
        ])
        self.assertEqual(self.parse(body), {20, 21, 22, 23, 24, 25, 26})

    def test_non_closing_references_and_bare_mentions_are_ignored(self):
        body = "\n".join([
            "Refs #100",
            "Ref #101",
            "Part of #102",
            "Related to #103",
            "See #104",
            "Addresses #105",
            "For #106",
            "Mentions #107 in passing.",
            f"https://github.com/{OWNER}/{REPO}/issues/108",
            f"Refs https://github.com/{OWNER}/{REPO}/issues/109",
            "Closes #110, #111",
        ])
        # Only #110 directly follows a closing keyword; #111 has no keyword.
        self.assertEqual(self.parse(body), {110})

    def test_other_repos_pr_urls_and_malformed_references_are_ignored(self):
        body = "\n".join([
            "Closes OtherOrg/NyxID#200",
            f"Fixes {OWNER}/OtherRepo#201",
            "Resolves foo/bar#202",
            "Closes https://github.com/OtherOrg/NyxID/issues/203",
            f"Fixes https://github.com/{OWNER}/OtherRepo/issues/204",
            f"Closes https://github.com/{OWNER}/{REPO}/pull/205",
            f"Fixes https://gitlab.com/{OWNER}/{REPO}/issues/206",
            "Prefix #207",
            "Unfixed #208",
            "non-fix #209",
            "auto-close #210",
            "Close#211",
            "Closing #212",
            "Fixing #213",
            "Resolving #214",
            "Fixes\n#215",
            "Closes #0",
            "Closes #216abc",
            f"Closes https://github.com/{OWNER}/{REPO}/issues/217/timeline",
            f"Closes https://github.com/{OWNER}/{REPO}/issues/218abc",
        ])
        self.assertEqual(self.parse(body), set())

    def test_code_blocks_inline_code_and_html_comments_are_ignored(self):
        body = "\n".join([
            "Inline `Closes #300` and ``Fixes #301`` must not match.",
            "````markdown",
            "```",
            "Closes #302",
            "```",
            "````",
            "~~~text",
            "Resolves #303",
            "~~~",
            "<!-- Fixes #304 -->",
            "<!--",
            "Closes #305",
            "-->",
            "Unclosed `backtick does not hide Closes #306.",
            "Real prose: Fixes #307",
        ])
        self.assertEqual(self.parse(body), {306, 307})

    def test_crlf_line_endings_in_pr_body_and_code_blocks(self):
        body = "```python\r\n# Closes #400\r\n```\r\n\r\nCloses #401\r\nFixes: #402\r\nRefs #403\r\n"
        self.assertEqual(self.parse(body), {401, 402})


class GitRangeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._repo_tmp, cls.commits = make_git_repo()

    @classmethod
    def tearDownClass(cls):
        cls._repo_tmp.cleanup()

    def run_git(self, cmd, **kwargs):
        env = (kwargs.get("env") or os.environ).copy()
        env["GIT_DIR"] = self.commits["repo"]
        kwargs["env"] = env
        return subprocess.run(cmd, **kwargs)

    def test_abbreviated_sha_and_first_parent_traversal(self):
        c = self.commits
        info = bs.resolve_commit_range(c["c0"][:9], c["c3"][:12], runner=self.run_git)
        self.assertTrue(info.usable)
        self.assertEqual(info.base_sha, c["c0"])
        self.assertEqual(info.head_sha, c["c3"])
        self.assertEqual(info.effective_base, c["c0"])
        # Second-parent feature commit must not appear.
        self.assertEqual(info.commits, (c["c3"], c["c2"], c["c1"]))
        self.assertNotIn(c["feature"], info.commits)
        self.assertEqual(info.warnings, ())

    def test_base_not_ancestor_diverged_uses_merge_base(self):
        c = self.commits
        info = bs.resolve_commit_range(c["diverged"][:9], c["c3"][:9], runner=self.run_git)
        self.assertTrue(info.usable)
        self.assertEqual(info.effective_base, c["c1"])
        self.assertEqual(info.commits, (c["c3"], c["c2"]))
        self.assertEqual(len(info.warnings), 1)
        self.assertIn("merge base", info.warnings[0])

    def test_rollback_where_head_is_ancestor_of_base_warns_and_skips(self):
        c = self.commits
        info = bs.resolve_commit_range(c["c3"][:9], c["c1"][:9], runner=self.run_git)
        self.assertFalse(info.usable)
        self.assertEqual(info.commits, ())
        self.assertIn("rollback", info.warnings[0])

    def test_unusable_ranges_return_unusable_with_warning(self):
        c = self.commits
        for base, head in (
            ("", c["c3"]),
            ("deadbeef0000", c["c3"]),
            (c["c0"], "deadbeef0000"),
            ("--flag", c["c3"]),
            (c["unrelated"], c["c3"]),
        ):
            with self.subTest(base=base, head=head):
                info = bs.resolve_commit_range(base, head, runner=self.run_git)
                self.assertFalse(info.usable)
                self.assertTrue(info.warnings)

    def test_identical_base_and_head_produces_empty_usable_range(self):
        c = self.commits
        info = bs.resolve_commit_range(c["c3"][:10], c["c3"], runner=self.run_git)
        self.assertTrue(info.usable)
        self.assertEqual(info.commits, ())
        self.assertEqual(info.warnings, ())


class BoardStatusTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._repo_tmp, cls.commits = make_git_repo()

    @classmethod
    def tearDownClass(cls):
        cls._repo_tmp.cleanup()

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.summary_file = Path(self.tmp.name) / "summary.md"
        self.gh = FakeGitHub(self.commits["repo"])

    def base_env(self, **extra):
        env = {
            "GITHUB_ACTIONS": "true",
            "GITHUB_REPOSITORY": REPO_FULL,
            "GITHUB_STEP_SUMMARY": str(self.summary_file),
            "BOARD_STATUS_TOKEN": "test-pat-secret",
        }
        env.update(extra)
        return env

    def make_config(self, **overrides):
        params = {
            "base": self.commits["c0"][:9],
            "head": self.commits["c3"][:12],
            "repo": None,
            "project_owner": OWNER,
            "project_number": 10,
            "field_name": "Status",
            "target_status": "Stage Review",
            "max_prs": 100,
            "dry_run": False,
        }
        params.update(overrides)
        return bs.Config(**params)

    def add_pr(self, sha, number, *, body="", closing_refs=None, closing_pages=None, merged=True, base_ref="dev", merge_sha=None):
        entry = {
            "number": number,
            "body": body,
            "merged_at": "2026-12-07T00:00:00Z" if merged else None,
            "base": {"ref": base_ref},
            "merge_commit_sha": sha if merge_sha is None else merge_sha,
        }
        self.gh.commit_pulls.setdefault(sha, []).append(entry)
        if closing_pages is None:
            closing_pages = [closing_refs or []]
        self.gh.pr_details[number] = {"body": body, "closing_pages": closing_pages}

    def run_script(self, config, env=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        use_env = self.base_env() if env is None else env
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = bs.run_update(config, env=use_env, runner=self.gh.run)
        return code, stdout.getvalue(), stderr.getvalue()

    def test_status_filtering_not_on_board_and_idempotency(self):
        c = self.commits
        # PR 101: GraphQL has #10 (this repo) and #999 (other repo, must ignore); body adds #11 and #12.
        self.add_pr(
            c["c1"],
            101,
            body="Fixes #11\nResolves #12\nRefs #50",
            closing_refs=[
                {"number": 10, "repository": {"nameWithOwner": REPO_FULL}},
                {"number": 999, "repository": {"nameWithOwner": "OtherOrg/OtherRepo"}},
            ],
        )
        # Non-matching PRs on the same commit must be ignored.
        self.add_pr(c["c1"], 901, body="Closes #91", merged=False)
        self.add_pr(c["c1"], 902, body="Closes #92", base_ref="main")
        self.add_pr(c["c1"], 903, body="Closes #93", merge_sha=c["c2"])

        # PR 102: references items in other statuses plus an issue not on board.
        self.add_pr(
            c["c2"],
            102,
            body="Closes #13\nFixes #14\nResolves #15\nClosed #16\nFixes #17\nCloses #18",
        )
        # PR 103: also references #10 (deduplicated) and an archived item #19.
        self.add_pr(c["c3"], 103, body=f"Closes https://github.com/{OWNER}/{REPO}/issues/10\nCloses #19")

        # Two pages of project items, including another repo's #11 and a PR #12.
        self.gh.set_items(
            [
                self.gh.make_item("item_10", 10, "Todo"),
                self.gh.make_item("item_11", 11, "In Progress"),
                self.gh.make_item("item_11_other", 11, "Done", repo="ChronoAIProject/OtherRepo"),
                self.gh.make_item("item_12_pr", 12, "Done", typename="PullRequest"),
                self.gh.make_item("item_12", 12, None),
                self.gh.make_item("item_13", 13, "Stage Review"),
            ],
            [
                self.gh.make_item("item_14", 14, "Release Ready"),
                self.gh.make_item("item_15", 15, "Prod Review"),
                self.gh.make_item("item_16", 16, "Done"),
                self.gh.make_item("item_17", 17, "Blocked"),
                self.gh.make_item("item_19", 19, "Todo", archived=True),
                self.gh.make_item("item_999", 999, "Todo"),
            ],
        )

        code, out, err = self.run_script(self.make_config())
        self.assertEqual(code, 0)
        self.assertEqual(err, "")
        self.assertEqual(
            [m["itemId"] for m in self.gh.mutations],
            ["item_10", "item_11", "item_12"],
        )
        for mutation in self.gh.mutations:
            self.assertEqual(mutation["projectId"], self.gh.project_id)
            self.assertEqual(mutation["fieldId"], self.gh.field_id)
            self.assertEqual(mutation["optionId"], "opt_stage_review")

        # Verify summary printed to stdout and written to GITHUB_STEP_SUMMARY.
        summary = self.summary_file.read_text(encoding="utf-8")
        for text in (out, summary):
            self.assertIn("`#10` (PR #103, #101): `Todo` -> `Stage Review`", text)
            self.assertIn("`#11` (PR #101): `In Progress` -> `Stage Review`", text)
            self.assertIn("`#12` (PR #101): `(unset)` -> `Stage Review`", text)
            self.assertIn("`#13` (PR #102): already Stage Review", text)
            self.assertIn("`#14` (PR #102): status is Release Ready", text)
            self.assertIn("`#15` (PR #102): status is Prod Review", text)
            self.assertIn("`#16` (PR #102): status is Done", text)
            self.assertIn("`#17` (PR #102): status is Blocked", text)
            self.assertIn("`#18` (PR #102): not on board", text)
            self.assertIn("`#19` (PR #103): not on board", text)
            self.assertNotIn("#50", text)
            self.assertNotIn("#999", text)
            self.assertNotIn("test-pat-secret", text)

        # Verify token plumbing: GH_TOKEN set, BOARD_STATUS_TOKEN and GITHUB_TOKEN stripped.
        for child_env in self.gh.gh_envs:
            self.assertEqual(child_env["GH_TOKEN"], "test-pat-secret")
            self.assertNotIn("BOARD_STATUS_TOKEN", child_env)
            self.assertNotIn("GITHUB_TOKEN", child_env)

        # Re-running over the exact same range changes nothing.
        self.gh.mutations.clear()
        code2, out2, _ = self.run_script(self.make_config())
        self.assertEqual(code2, 0)
        self.assertEqual(self.gh.mutations, [])
        self.assertIn("`#10` (PR #103, #101): already Stage Review", out2)
        self.assertIn("`#11` (PR #101): already Stage Review", out2)
        self.assertIn("`#12` (PR #101): already Stage Review", out2)

    def test_done_issue_closed_by_a_deployed_pr_moves(self):
        c = self.commits
        self.add_pr(c["c1"], 201, body="Closes #30\nCloses #31\nCloses #32\nCloses #33")
        self.add_pr(c["c2"], 202, body="Fixes #34\nFixes #35\nFixes #36")
        self.gh.set_items(
            [
                # Closed at merge by a PR in the range: moves.
                self.gh.make_item("item_30", 30, "Done", state="CLOSED", closed_by=201),
                # Closed by a PR outside the range: stays Done.
                self.gh.make_item("item_31", 31, "Done", state="CLOSED", closed_by=150),
                # Closed by hand or by a commit: stays Done.
                self.gh.make_item("item_32", 32, "Done", state="CLOSED"),
                self.gh.make_item("item_33", 33, "Done", state="CLOSED", closed_by="commit"),
                # Reopened after a PR closed it, then set Done by hand: stays Done.
                self.gh.make_item("item_34", 34, "Done", state="OPEN", closed_by=202),
                # Later statuses are never moved back, even when the PR closed them.
                self.gh.make_item("item_35", 35, "Release Ready", state="CLOSED", closed_by=202),
                self.gh.make_item("item_36", 36, "Prod Review", state="CLOSED", closed_by=202),
            ]
        )

        code, out, err = self.run_script(self.make_config())
        self.assertEqual(code, 0)
        self.assertEqual(err, "")
        self.assertEqual([m["itemId"] for m in self.gh.mutations], ["item_30"])
        self.assertIn("`#30` (PR #201): `Done (closed by #201)` -> `Stage Review`", out)
        self.assertIn("`#31` (PR #201): status is Done", out)
        self.assertIn("`#32` (PR #201): status is Done", out)
        self.assertIn("`#33` (PR #201): status is Done", out)
        self.assertIn("`#34` (PR #202): status is Done", out)
        self.assertIn("`#35` (PR #202): status is Release Ready", out)
        self.assertIn("`#36` (PR #202): status is Prod Review", out)

    def test_dry_run_reads_everything_and_writes_nothing(self):
        c = self.commits
        self.add_pr(c["c1"], 101, body="Closes #10")
        self.gh.set_items([self.gh.make_item("item_10", 10, "Todo")])

        code, out, _ = self.run_script(self.make_config(dry_run=True))
        self.assertEqual(code, 0)
        self.assertEqual(self.gh.mutations, [])
        self.assertEqual(self.gh.item_status["item_10"][0], "Todo")
        self.assertIn("(dry-run)", out)
        self.assertIn("Would move (dry-run): 1", out)
        self.assertIn("`#10` (PR #101): `Todo` -> `Stage Review`", out)
        self.assertIn("Would move (dry-run)", self.summary_file.read_text(encoding="utf-8"))

    def test_missing_token_prints_one_notice_and_makes_no_calls(self):
        for env in (
            {"GITHUB_ACTIONS": "true", "BOARD_STATUS_TOKEN": "", "GITHUB_TOKEN": "default-tok"},
            {"GITHUB_ACTIONS": "true", "BOARD_STATUS_TOKEN": "   "},
            {"GITHUB_ACTIONS": "true", "GITHUB_TOKEN": "default-tok"},
            {"BOARD_STATUS_TOKEN": ""},
        ):
            with self.subTest(env=env):
                self.gh.calls.clear()
                calls = []

                def spy(cmd, **kwargs):
                    calls.append(cmd)
                    return self.gh.run(cmd, **kwargs)

                stdout = io.StringIO()
                with redirect_stdout(stdout):
                    code = bs.run_update(self.make_config(), env=env, runner=spy)
                self.assertEqual(code, 0)
                self.assertEqual(calls, [])
                notice_lines = [line for line in stdout.getvalue().splitlines() if line.startswith("::notice::")]
                self.assertEqual(len(notice_lines), 1)
                self.assertNotIn("::warning::", stdout.getvalue())
                self.assertNotIn("::error::", stdout.getvalue())

    def test_local_run_without_board_token_env_uses_gh_login(self):
        c = self.commits
        self.add_pr(c["c1"], 101, body="Closes #10")
        self.gh.set_items([self.gh.make_item("item_10", 10, "Todo")])
        code, out, _ = self.run_script(
            self.make_config(dry_run=True, repo=REPO_FULL),
            env={"PATH": os.environ.get("PATH", "")},
        )
        self.assertEqual(code, 0)
        self.assertIn("`#10` (PR #101): `Todo` -> `Stage Review`", out)
        self.assertNotIn("GH_TOKEN", self.gh.gh_envs[0])

    def test_pr_cap_warns_and_stops_at_limit(self):
        c = self.commits
        self.add_pr(c["c3"], 103, body="Closes #30")
        self.add_pr(c["c2"], 102, body="Closes #20")
        self.add_pr(c["c1"], 101, body="Closes #10")
        self.gh.set_items([
            self.gh.make_item("item_30", 30, "Todo"),
            self.gh.make_item("item_20", 20, "Todo"),
            self.gh.make_item("item_10", 10, "Todo"),
        ])

        code, out, _ = self.run_script(self.make_config(max_prs=2))
        self.assertEqual(code, 0)
        self.assertIn("::warning::Reached PR cap (2)", out)
        self.assertEqual([m["itemId"] for m in self.gh.mutations], ["item_20", "item_30"])

    def test_unusable_range_exits_zero_with_warning_and_no_gh_calls(self):
        code, out, _ = self.run_script(self.make_config(base=""))
        self.assertEqual(code, 0)
        self.assertIn("::warning::", out)
        self.assertEqual(self.gh.calls, [])

    def test_env_var_overrides_project_field_and_option(self):
        c = self.commits
        self.gh = FakeGitHub(
            c["repo"],
            project_owner="OtherOrg",
            project_number=42,
            field_name="Stage",
            target_option="QA Ready",
        )
        self.add_pr(c["c1"], 101, body="Closes #10")
        self.gh.set_items([self.gh.make_item("item_10", 10, "Todo")])
        env = self.base_env(
            BOARD_PROJECT_OWNER="OtherOrg",
            BOARD_PROJECT_NUMBER="42",
            BOARD_STATUS_FIELD="Stage",
            BOARD_TARGET_STATUS="QA Ready",
        )
        args = bs.parse_args(["--base", c["c0"][:9], "--head", c["c3"][:9]])
        config = bs.build_config(args, env=env)
        code, out, _ = self.run_script(config, env=env)
        self.assertEqual(code, 0)
        self.assertEqual(len(self.gh.mutations), 1)
        self.assertEqual(self.gh.mutations[0]["optionId"], "opt_custom")
        self.assertIn("`OtherOrg` #42", out)
        self.assertIn("`Todo` -> `QA Ready`", out)

    def test_closing_issues_graphql_pagination(self):
        c = self.commits
        self.add_pr(
            c["c1"],
            101,
            body="",
            closing_pages=[
                [{"number": 10, "repository": {"nameWithOwner": REPO_FULL}}],
                [{"number": 11, "repository": {"nameWithOwner": REPO_FULL}}],
            ],
        )
        self.gh.set_items([
            self.gh.make_item("item_10", 10, "Todo"),
            self.gh.make_item("item_11", 11, "In Progress"),
        ])
        code, _, _ = self.run_script(self.make_config())
        self.assertEqual(code, 0)
        self.assertEqual([m["itemId"] for m in self.gh.mutations], ["item_10", "item_11"])

    def test_mutation_error_continues_other_items_and_exits_nonzero(self):
        c = self.commits
        self.add_pr(c["c1"], 101, body="Closes #10\nCloses #11")
        self.gh.set_items([
            self.gh.make_item("item_10", 10, "Todo"),
            self.gh.make_item("item_11", 11, "Todo"),
        ])
        self.gh.fail_item_ids.add("item_10")

        code, out, _ = self.run_script(self.make_config())
        self.assertEqual(code, 1)
        self.assertEqual([m["itemId"] for m in self.gh.mutations], ["item_10", "item_11"])
        self.assertIn("::error::Failed to update #10", out)
        self.assertIn("`#11` (PR #101): `Todo` -> `Stage Review`", out)

    def test_missing_project_or_option_raises_board_error(self):
        c = self.commits
        self.add_pr(c["c1"], 101, body="Closes #10")
        self.gh.missing_project = True
        with self.assertRaisesRegex(bs.BoardError, "was not found"):
            self.run_script(self.make_config())

        self.gh.missing_project = False
        with self.assertRaisesRegex(bs.BoardError, "Nonexistent"):
            self.run_script(self.make_config(target_status="Nonexistent"))

    def test_main_cli_empty_base_and_missing_token_exit_zero(self):
        out = io.StringIO()
        with patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "BOARD_STATUS_TOKEN": ""}, clear=True), \
                patch.object(bs.subprocess, "run", side_effect=AssertionError("must not shell out")), \
                redirect_stdout(out):
            self.assertEqual(bs.main(["--base", "", "--head", self.commits["c3"]]), 0)
        self.assertEqual(len([l for l in out.getvalue().splitlines() if l.startswith("::notice::")]), 1)

        out2 = io.StringIO()
        env = self.base_env()
        with patch.dict(os.environ, env, clear=True), \
                patch.object(bs.subprocess, "run", side_effect=self.gh.run), \
                redirect_stdout(out2):
            self.assertEqual(bs.main(["--base", "", "--head", self.commits["c3"]]), 0)
        self.assertIn("::warning::Base commit is empty", out2.getvalue())

    def test_main_redacts_token_on_gh_error(self):
        secret = "ghp_super_secret_value_12345"
        real_run = subprocess.run

        def failing_runner(cmd, **kwargs):
            if cmd[0] == "git":
                env = (kwargs.get("env") or os.environ).copy()
                env["GIT_DIR"] = self.commits["repo"]
                kwargs["env"] = env
                return real_run(cmd, **kwargs)
            return subprocess.CompletedProcess(cmd, 1, stdout="", stderr=f"auth failed for {secret}")

        out = io.StringIO()
        env = self.base_env(BOARD_STATUS_TOKEN=secret, PATH=os.environ.get("PATH", ""))
        with patch.dict(os.environ, env, clear=True), \
                patch.object(bs.subprocess, "run", side_effect=failing_runner), \
                redirect_stdout(out):
            code = bs.main(["--base", self.commits["c0"][:9], "--head", self.commits["c1"][:9]])
        self.assertEqual(code, 1)
        self.assertIn("::error::", out.getvalue())
        self.assertNotIn(secret, out.getvalue())


class WorkflowContractTests(unittest.TestCase):
    def test_publish_dev_images_wires_board_status_job(self):
        workflow = load_workflow_with_action_tags(".github/workflows/publish-dev-images.yml")
        deploy = workflow["jobs"]["deploy-staging"]
        self.assertEqual(
            deploy["outputs"],
            {
                "deployed": "${{ steps.rollout.outputs.deployed }}",
                "previous": "${{ steps.rollout.outputs.previous }}",
                "outcome": "${{ steps.nyxbot.outputs.outcome }}",
            },
        )

        board = workflow["jobs"]["board-status"]
        self.assertEqual(board["needs"], "deploy-staging")
        condition = " ".join(board["if"].split())
        self.assertIn("needs.deploy-staging.outputs.deployed == 'true'", condition)
        self.assertIn("needs.deploy-staging.outputs.outcome == 'passed'", condition)
        self.assertIn("needs.deploy-staging.outputs.outcome == 'skipped'", condition)
        self.assertNotIn("always()", condition)
        self.assertNotIn("failure()", condition)
        self.assertEqual(board["permissions"], {"contents": "read"})
        self.assertTrue(board["continue-on-error"])
        self.assertLessEqual(board["timeout-minutes"], 15)
        self.assertNotIn("environment", board)

        deploy_checkout = deploy["steps"][0]
        board_checkout, run_step = board["steps"]
        self.assertEqual(board_checkout["uses"], deploy_checkout["uses"])
        self.assertEqual(board_checkout[USES_WITH_TAG], deploy_checkout[USES_WITH_TAG])
        self.assertEqual(board_checkout["with"]["fetch-depth"], 0)
        self.assertEqual(board_checkout["with"]["sparse-checkout"], ".github/scripts")
        self.assertIs(board_checkout["with"]["persist-credentials"], False)

        self.assertEqual(
            run_step["env"],
            {
                "BOARD_STATUS_TOKEN": "${{ secrets.BOARD_STATUS_TOKEN }}",
                "PREVIOUS_COMMIT": "${{ needs.deploy-staging.outputs.previous }}",
            },
        )
        self.assertNotIn("${{", run_step["run"])
        self.assertIn("board_status.py", run_step["run"])


if __name__ == "__main__":
    unittest.main()
