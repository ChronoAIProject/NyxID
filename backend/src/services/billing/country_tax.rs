//! Default-off prospective country-tax readiness. Stored tax snapshots settle
//! admitted work; this module gates only new wallet-funded work and quotes.
pub(crate) mod claim;
mod policy;
mod reconcile;
mod state;
pub use policy::CountryTaxPolicy;
pub use reconcile::ReverifyCountryTax;
pub(crate) use reconcile::{ReverifyContext, reconcile_due, reconcile_owner, reverify};
pub(crate) use state::{
    before_credit, profile_changed_in_session, require_ready, require_ready_in_session,
    terminal_capture_in_session,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaxAssignmentError {
    Unsupported,
    Definite,
    Uncertain,
}
