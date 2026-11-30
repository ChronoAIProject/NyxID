# Verified provider constraints for organization credit funding

The pinned provider constraints below govern the local atomic overlay in
[`integrations/lago-wallet-transfer`](../../integrations/lago-wallet-transfer/README.md).
The upstream API alone does not offer the required transfer capability.

Lago API v1.50.0 was inspected at commit
`32efd35931cca340050c2623d811b14e75d78de9`.

- The [wallet transaction controller](https://github.com/getlago/lago-api/blob/32efd35931cca340050c2623d811b14e75d78de9/app/controllers/api/v1/wallet_transactions_controller.rb)
  accepts one wallet ID and paid/granted/voided credits. It exposes no atomic
  cross-wallet transfer, replay key, or source purchase-lot selector.
- [CreateFromParamsService](https://github.com/getlago/lago-api/blob/32efd35931cca340050c2623d811b14e75d78de9/app/services/wallet_transactions/create_from_params_service.rb)
  creates paid transactions as pending and enqueues BillPaidCreditJob. Granted
  credits settle immediately and retain the granted classification. Amounts are
  floored to five decimal places.
- The [wallet transaction model](https://github.com/getlago/lago-api/blob/32efd35931cca340050c2623d811b14e75d78de9/app/models/wallet_transaction.rb)
  and inspected schema do not provide a unique operation name/idempotency
  constraint. Granted funds have priority ahead of purchased funds.
- The public void operation cannot select an inbound purchase lot, although the
  internal VoidService supports an optional specific inbound transaction.

Do not infer exactly-once external effects from a local lease plus a lookup by
nonunique name: an earlier timed-out provider request can still complete later.
Do not infer paid-credit transfer support from the paid checkout path, or assume
provider-granted destination transactions preserve purchase provenance/expiry
and reporting without an explicit, verified contract.

The overlay preserves ownership, accounting, tax, invoices, expiry and recovery.
NyxID refuses purchased transfers with code 13500 when the provider capability
is disabled or unavailable.

## Atomic provider extension

The overlay and its real Rails/PostgreSQL contract tests implement these
requirements against the pinned source:

- Versioned transfer creation and receipt readback, with a unique provider-org
  and operation UUID key, immutable canonical request and immutable result.
- One PostgreSQL transaction acquires both customer prepaid-credit advisory
  locks in stable ID order, then locks/reloads both active traceable wallets.
- Require the same currency/rate and an exact credits-to-cents round trip.
  Provider credit columns use decimal(30,5), while remaining monetary amounts
  use integer cents; transfer validation must respect both constraints.
- Allocate explicitly selected settled purchased inbound lots, using the
  specific-inbound path in
  [TrackConsumptionService](https://github.com/getlago/lago-api/blob/32efd35931cca340050c2623d811b14e75d78de9/app/services/wallet_transactions/track_consumption_service.rb).
- Create a source outbound transfer and destination settled purchased fragments
  with original settlement/provenance, without BillPaidCreditJob or a new payment.
  Retain original purchase expiry in both provider receipts and NyxID expiry.
- Transfer balance updates must not increment usage-consumption counters. The
  existing generic decrease service is unsuitable without this distinction.
- Use the same
  [Customers::LockService](https://github.com/getlago/lago-api/blob/32efd35931cca340050c2623d811b14e75d78de9/app/services/customers/lock_service.rb)
  coordination that existing provider writers use. Refresh/webhook effects occur
  after commit. Exact receipt readback makes ambiguous retries recoverable.
- NyxID must reserve funds and fence both wallets before the provider effect,
  then recover by immutable receipt and commit snapshots plus balanced journal
  changes with durable recovery state.

The overlay adds transfer, targeted expiry and capability routes documented in
the [runbook](../../integrations/lago-wallet-transfer/README.md). Production
provider deployment is an independent operation. Configure
`LAGO_WALLET_TRANSFER_CAPABILITY=v1` only after installing and verifying the
provider overlay and upgrading and draining all NyxID API replicas and workers.
Automatic serving-fleet convergence activates `billing:org-credit-funding-v1`;
legacy roster/drain declarations are advisory and cannot prove old writers stopped.
