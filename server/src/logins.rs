//! Passwords: limits on how often they can be tried, and on how much work checking them can cause.

use crate::api::{ApiError, Res, bad};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::http::StatusCode;
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const WINDOW: Duration = Duration::from_secs(60);
/// Attempts within the window from one source for one name.
const SAME: usize = 10;
/// Attempts within the window from one source, whatever the names.
const SOURCE: usize = 30;
/// Attempts within the window for one name from everywhere. After these, each source has one, so that nobody can keep
/// the real user out by using them up.
const NAME: usize = 20;
/// How many attempts are remembered. The oldest are forgotten first, so that nobody can fill this up for others.
const KEPT: usize = 4096;
/// Checking one password takes 19 MB of memory and a processor core.
const AT_ONCE: usize = 2;
const PATIENCE: Duration = Duration::from_secs(15);

struct Attempt {
    at: Instant,
    source: u64,
    name: u64,
}

pub struct Logins {
    /// Names and sources are kept as numbers, so an attempt takes the same memory whatever was sent.
    hash: RandomState,
    recent: Mutex<VecDeque<Attempt>>,
    turns: Arc<Semaphore>,
}

impl Default for Logins {
    fn default() -> Self {
        Self { hash: RandomState::new(), recent: Default::default(), turns: Arc::new(Semaphore::new(AT_ONCE)) }
    }
}

impl Logins {
    /// Counts an attempt before its password is checked, so parallel guesses cannot slip past the limit.
    pub fn attempt(&self, source: impl Hash, name: &str) -> Res<()> {
        if self.count(Instant::now(), self.hash.hash_one(source), self.name(name)) {
            Ok(())
        } else {
            Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Wait a minute and try again.".into()))
        }
    }

    /// Forgets the attempts that led to the right password.
    pub fn succeeded(&self, source: impl Hash, name: &str) {
        let (source, name) = (self.hash.hash_one(source), self.name(name));
        self.recent.lock().unwrap().retain(|a| a.source != source || a.name != name);
    }

    fn name(&self, name: &str) -> u64 {
        self.hash.hash_one(name.trim().to_lowercase())
    }

    fn count(&self, now: Instant, source: u64, name: u64) -> bool {
        let mut recent = self.recent.lock().unwrap();
        while recent.front().is_some_and(|a| now.duration_since(a.at) >= WINDOW) {
            recent.pop_front();
        }
        let (mut same, mut from_source, mut for_name) = (0, 0, 0);
        for a in recent.iter() {
            same += usize::from(a.source == source && a.name == name);
            from_source += usize::from(a.source == source);
            for_name += usize::from(a.name == name);
        }
        if same >= SAME || from_source >= SOURCE || (for_name >= NAME && same > 0) {
            return false;
        }
        if recent.len() >= KEPT {
            recent.pop_front();
        }
        recent.push_back(Attempt { at: now, source, name });
        true
    }

    /// Runs the work on a password when it is its turn.
    async fn work<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Res<T> {
        let Ok(Ok(turn)) = tokio::time::timeout(PATIENCE, self.turns.clone().acquire_owned()).await else {
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "The server is busy. Try again in a moment.".into()));
        };
        // The work goes on when the visitor leaves, so the turn ends with the work and not with the visit.
        let work = move |_turn: OwnedSemaphorePermit| f();
        Ok(tokio::task::spawn_blocking(move || work(turn)).await?)
    }

    pub async fn hash_password(&self, pw: String) -> Res<String> {
        if pw.chars().count() < 8 {
            return bad("Use a password of at least 8 characters.");
        }
        let h = self.work(move || Argon2::default().hash_password(pw.as_bytes()).map(|h| h.to_string())).await?;
        h.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }

    /// Without a stored password this does the same work, so response time does not reveal which names exist.
    pub async fn password_ok(&self, pw: String, stored: Option<String>) -> Res<bool> {
        static DUMMY: LazyLock<String> = LazyLock::new(|| Argon2::default().hash_password(b"unused").map(|h| h.to_string()).unwrap_or_default());
        self.work(move || {
            let right = PasswordHash::new(stored.as_ref().unwrap_or(&DUMMY)).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok());
            right && stored.is_some()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tries(l: &Logins, now: Instant, source: u64, name: u64, n: usize) -> usize {
        (0..n).filter(|_| l.count(now, source, name)).count()
    }

    #[test]
    fn limits_each_source_and_each_name() {
        let (l, now) = (Logins::default(), Instant::now());
        assert_eq!(tries(&l, now, 1, 1, 50), SAME);
        // Other names do not help this source for long, and others are not affected.
        assert_eq!((100..200).filter(|name| l.count(now, 1, *name)).count(), SOURCE - SAME);
        assert_eq!(tries(&l, now, 2, 1, 1), 1);
        assert_eq!(tries(&l, now + WINDOW, 1, 1, 50), SAME);
    }

    #[test]
    fn nobody_can_use_up_the_attempts_of_someone_else() {
        let (l, now) = (Logins::default(), Instant::now());
        let guesses: usize = (100..400).map(|source| tries(&l, now, source, 1, 50)).sum();
        assert_eq!(guesses, NAME + 298, "each source has one attempt once the name is under attack");
        assert!(l.count(now, 1, 1));
    }

    #[test]
    fn remembers_a_fixed_number_of_attempts() {
        let (l, now) = (Logins::default(), Instant::now());
        for i in 0..3 * KEPT as u64 {
            assert!(l.count(now, i, i));
        }
        assert_eq!(l.recent.lock().unwrap().len(), KEPT);
        assert!(l.count(now, u64::MAX, 1));
    }

    #[test]
    fn the_right_password_clears_only_its_own_attempts() {
        let l = Logins::default();
        for _ in 0..SAME {
            l.attempt("phone", "Ann").unwrap_or_else(|_| panic!("too early"));
            l.attempt("tablet", "Ann").unwrap_or_else(|_| panic!("too early"));
        }
        assert!(l.attempt("phone", " ann ").is_err());
        l.succeeded("phone", "ANN");
        assert!(l.attempt("phone", "ann").is_ok() && l.attempt("tablet", "ann").is_err());
    }

    #[tokio::test]
    async fn works_on_few_passwords_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static NOW: AtomicUsize = AtomicUsize::new(0);
        let l = Logins::default();
        let most = futures_util::future::join_all((0..20).map(|_| {
            l.work(|| {
                let n = NOW.fetch_add(1, SeqCst) + 1;
                std::thread::sleep(Duration::from_millis(5));
                NOW.fetch_sub(1, SeqCst);
                n
            })
        }));
        let most = most.await.into_iter().map(|r| r.unwrap_or(usize::MAX)).max();
        assert_eq!(most, Some(AT_ONCE));
    }
}
