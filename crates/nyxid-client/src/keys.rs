use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use http::{Request, StatusCode};
use jsonwebtoken::{
    DecodingKey,
    jwk::{JwkSet, KeyAlgorithm, PublicKeyUse},
};
use tokio::sync::watch;

use crate::{
    Endpoint, Error, NoAnswer, Refusal,
    nyxid::{About, Inner},
    platform::{KeyInstant as Instant, spawn},
};

/// A key that NyxID withdraws counts here no longer than this.
const LIVES: Duration = Duration::from_secs(60);
/// A token can name any key, so an unknown one leads to a question only this often.
const UNKNOWN: Duration = Duration::from_secs(5);
/// Keys that are younger than this last through a sign-in.
const YOUNG: Duration = Duration::from_secs(30);
/// Those who waited for a question that failed do not each wait for one more.
const FAILED: Duration = Duration::from_secs(1);
/// A question that was already on its way may not say what this caller needs, but the next one does.
const QUESTIONS: usize = 2;

/// NyxID's public keys, in memory.
#[derive(Default)]
pub(crate) struct Keys(Mutex<State>);

#[derive(Default)]
struct State {
    known: Option<Set>,
    /// How often [`Keys::forget`] was called.
    forgotten: u64,
    /// When and why the last question failed, if it did.
    failed: Option<(Instant, Error)>,
    /// It closes when the question that is on its way has ended.
    asking: Option<watch::Receiver<()>>,
}

struct Set {
    keys: Arc<Jwks>,
    asked: Instant,
    forgotten: u64,
}

/// What a caller needs from the set. No set counts longer than [`LIVES`].
#[derive(Clone, Copy)]
pub(crate) enum Need<'a> {
    /// The key with this name.
    Key(&'a str),
    /// Any keys that will not run out in the middle of a sign-in.
    Young,
    /// Keys that show that NyxID gives them now.
    JustNow,
}

impl Set {
    fn has(&self, need: Need<'_>) -> bool {
        let age = self.asked.elapsed();
        match need {
            Need::Key(id) => age < UNKNOWN || (age < LIVES && self.keys.0.contains_key(id)),
            Need::Young => age < YOUNG,
            Need::JustNow => age < UNKNOWN,
        }
    }
}

enum Found {
    Keys(Arc<Jwks>),
    /// NyxID has just not answered.
    Failed(Error),
    /// Look again when this closes.
    Wait(watch::Receiver<()>),
}

impl Keys {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn forget(&self) {
        self.state().forgotten += 1;
    }

    /// Get the set that this caller needs, asking NyxID once if it is not at hand.
    pub async fn get(&self, nyxid: &Arc<Inner>, need: Need<'_>) -> Result<Arc<Jwks>, Error> {
        for _ in 0..=QUESTIONS {
            match self.find(nyxid, need) {
                Found::Keys(keys) => return Ok(keys),
                Found::Failed(why) => return Err(why),
                // It never sends anything, so this ends when the question ends.
                Found::Wait(mut end) => drop(end.changed().await),
            }
        }
        Err(NoAnswer::TooSlow.into())
    }

    fn find(&self, nyxid: &Arc<Inner>, need: Need<'_>) -> Found {
        let mut state = self.state();
        if let Some(set) = &state.known
            && set.forgotten == state.forgotten
            && set.has(need)
        {
            return Found::Keys(Arc::clone(&set.keys));
        }
        if let Some(end) = &state.asking
            && end.has_changed().is_ok()
        {
            return Found::Wait(end.clone());
        }
        if let Some((at, why)) = state.failed
            && at.elapsed() < FAILED
        {
            return Found::Failed(why);
        }
        let (ends, end) = watch::channel(());
        state.asking = Some(end.clone());
        // Both from before the question, so that nothing that happens during it is lost.
        let (asked, forgotten) = (Instant::now(), state.forgotten);
        let nyxid = Arc::clone(nyxid);
        // In a task of its own, because the caller may leave before the answer comes. Otherwise callers
        // who are in a hurry would ask again and again, and never learn a key.
        spawn(async move {
            let said = ask(&nyxid).await;
            let mut state = nyxid.keys.state();
            state.failed = said.as_ref().err().map(|why| (Instant::now(), *why));
            if let Ok(keys) = said {
                state.known = Some(Set {
                    keys: Arc::new(keys),
                    asked,
                    forgotten,
                });
            }
            drop(state);
            drop(ends);
        });
        Found::Wait(end)
    }
}

async fn ask(nyxid: &Inner) -> Result<Jwks, Error> {
    let request = Request::get(nyxid.address(Endpoint::PublicKeys).as_str())
        .body(Vec::new())
        .map_err(|_| Error::Misconfigured)?;
    let (status, body) = nyxid.ask(About::PublicKeys, request).await?;
    let keys = (status == StatusCode::OK).then(|| Jwks::from_json(&body));
    Ok(keys.flatten().ok_or(NoAnswer::Status(status))?)
}

/// A trusted set of public keys for offline ID token checks.
pub struct Jwks(HashMap<String, DecodingKey>);

impl Jwks {
    pub(crate) fn key(&self, id: &str) -> Result<&DecodingKey, Refusal> {
        self.0.get(id).ok_or(Refusal::UnknownKey)
    }

    /// Read the JWKS document from your own trusted source. None if it cannot be read or has no key for
    /// signatures.
    pub fn from_json(body: &[u8]) -> Option<Self> {
        let set: JwkSet = serde_json::from_slice(body).ok()?;
        let mut keys = HashMap::new();
        for key in &set.keys {
            let signs = key
                .common
                .public_key_use
                .as_ref()
                .is_none_or(|usage| *usage == PublicKeyUse::Signature);
            let rs256 = key
                .common
                .key_algorithm
                .is_none_or(|algorithm| algorithm == KeyAlgorithm::RS256);
            if let (true, true, Some(id), Ok(decoding)) =
                (signs, rs256, &key.common.key_id, DecodingKey::from_jwk(key))
            {
                keys.insert(id.clone(), decoding);
            }
        }
        // NyxID always has a key that signs.
        (!keys.is_empty()).then_some(Self(keys))
    }
}
