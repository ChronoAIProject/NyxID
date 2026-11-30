@AGENTS.md

All agent instructions for this repository are in [AGENTS.md](AGENTS.md) (section numbers unchanged). Read it first. Code comments that cite `CLAUDE.md §N` refer to the numbered [Critical Rules](AGENTS.md#critical-rules).

Agent avatar storage, rollout, presentation, and renderer contracts are documented in [Agent avatars](docs/chat/13-agent-avatars.md).

Organization credit funding uses `CreditTransferUnsupported` (HTTP 501, `credit_transfer_unsupported`, code **13500**). Purchased transfers require the pinned atomic Lago `wallet-transfer-v1` overlay; never substitute generic void/grant operations. Enable `experimental:org-credit-funding` and issuer `allow_org_transfer` only after automatic fleet convergence activates `billing:org-credit-funding-v1`. See [the funding contract](docs/plans/org-credit-funding.md).
