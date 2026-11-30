# Atomic Lago wallet transfer extension

The extension implements the NyxID v1 purchased-credit transfer and explicit
purchase-lot expiry contract for Lago v1.50.0. The migration, Rails service and
controller files are applied as an overlay in the local test image.

The test image is pinned to
`getlago/api:v1.50.0@sha256:8f0c7997c4fb1a891f5cfcb364849250ca3b659bfe2b7ef7e82be62c7bfc83b8`.
Its copies of `WalletTransactions::CreateFromParamsService`,
`WalletTransactions::TrackConsumptionService`, `Customers::LockService` and
`Api::V1::WalletsController` were byte-for-byte matched against upstream
commit [32efd35931cca340050c2623d811b14e75d78de9](https://github.com/getlago/lago-api/tree/32efd35931cca340050c2623d811b14e75d78de9).

Run the isolated Rails/PostgreSQL/Redis contract from this directory.

```sh
./run-contract-test.sh
```

The test creates fresh disposable databases and uses actual Rails request
authentication, provider models and PostgreSQL transaction/advisory locks.
It checks immutable replay and rejection, exact balance conservation,
purchase-lot provenance, no new invoice or usage counter movement,
scope and authority, targeted expiry on a mixed wallet, the traceability
default of NyxID wallet provisioning, competition against native specific-lot
void, and two concurrent opposing transfers.

Set `NYXID_PROVIDER_BRIDGE_BINARY` to the absolute path of the compiled NyxID
server unit-test executable to also test the Rust HTTP client against a real
local Rails API. The runner seeds a separate private fixture and opens only a
localhost port. It removes the temporary credentials and containers at exit.
The runner requires exactly one passing Rust bridge test and rejects an empty
test selection.
For a Docker VM that shares only the home directory, set `TMPDIR` to a private
directory under your home so the Rust process can read the mounted fixture.

The API extensions are:

- `POST /api/v1/wallet_transfers` and `GET /api/v1/wallet_transfers/{operation_id}`
- `POST /api/v1/wallet_expirations` and `GET /api/v1/wallet_expirations/{operation_id}`
- `GET /api/v1/wallet_transfer_capabilities/{wallet_id}`

The two mutation routes share the organization-scoped immutable operation
identity. Receipt readback uses the same authentication and wallet-transaction
read permission as the upstream wallet transactions controller. A definitive
rejection persists a terminal receipt and later attempts using that exact
identity return the same rejection. A conflicting payload returns HTTP 409.

Wallets must be active, traceable, USD-denominated at rate 1, and have no
wallet-wide expiration. New NyxID provisioning through the upstream wallet
creation route was verified to create a traceable wallet for a fresh customer.
A legacy nontraceable wallet is reported as ineligible. Any future migration
of such a wallet must reconstruct the original settled purchased lots from
verified immutable purchase and consumption history, reconcile their total
to both settled and accrued provider balances, and serialize conversion
against all wallet writers. If provenance cannot be verified, the wallet
remains ineligible for transfers.

NyxID enables the client contract through
`LAGO_WALLET_TRANSFER_CAPABILITY=v1` after the provider extension and all
NyxID reader/writer replicas are installed and verified. A default upstream
provider returns an unavailable transfer capability.
