// Historical v2 envelopes captured from the fixture writers at 865326055.

pub(super) const UNMARKED_FACTOR: &str = concat!(
    "0202003c5564a642a142db9b49d9f92fec4f9bf4ed15089792d507f6929b5ec495e7fab660e44ef4",
    "caff966635183dcf3ae6448cd8456866cb74a03b4afbe139aa53f6ded89dd1e3c7047ac88c353687",
    "0490e5e74b847ade2cb03d09aa391721c27874f8e18af383cf1ee6c1e26da6bb321142ef49943ef1",
    "d271da66",
);

// Synthetic enrollment from totp-rs 5.7.1, using Secret::generate_secret,
// TOTP::get_url and TOTP::generate at 1_800_000_000 and 1_800_000_030.
pub(super) const V5_SEED: &str = "SZJMR7RZJ27GWHH4KLQJQ7BBDRJJYMSU";
pub(super) const V5_URL: &str = "otpauth://totp/NyxID:fixture%40example.test?secret=SZJMR7RZJ27GWHH4KLQJQ7BBDRJJYMSU&issuer=NyxID";
pub(super) const V5_CODES: [&str; 2] = ["794316", "004246"];
