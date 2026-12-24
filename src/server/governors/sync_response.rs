//! Waiting admission for the listings that every sync client polls.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

use crate::error::{ApiError, ApiResult};

const SYNC_RESPONSES: usize = 32;
/// A desktop app syncs two connections at a time and reads one folder at a time
/// in each, so this serves four devices of one person without any waiting.
const SYNC_RESPONSES_PER_ACTOR: usize = 8;
/// Requests that hold a place or wait for one. The rest are refused at once, so
/// that waiting itself stays bounded.
const SYNC_REQUESTS: usize = 512;
const SYNC_REQUESTS_PER_ACTOR: usize = 64;
/// Desktop clients give up after 45 seconds. Leave them time for the delivery.
const SYNC_RESPONSE_WAIT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub(crate) struct SyncResponseGovernor {
    all: Arc<Places>,
    actors: Arc<Mutex<HashMap<String, Weak<Places>>>>,
}

struct Places {
    responses: Arc<Semaphore>,
    requests: Arc<Semaphore>,
}

impl Places {
    fn new(responses: usize, requests: usize) -> Arc<Self> {
        Arc::new(Self {
            responses: Arc::new(Semaphore::new(responses)),
            requests: Arc::new(Semaphore::new(requests)),
        })
    }
}

pub(crate) struct SyncResponsePermit {
    _responses: [OwnedSemaphorePermit; 2],
    _requests: [OwnedSemaphorePermit; 2],
    /// Keeps this person's places registered while one of them is in use.
    _actor: Arc<Places>,
}

impl Default for SyncResponseGovernor {
    fn default() -> Self {
        Self {
            all: Places::new(SYNC_RESPONSES, SYNC_REQUESTS),
            actors: Arc::default(),
        }
    }
}

impl SyncResponseGovernor {
    /// Wait in line for a place that lasts until the response is delivered.
    ///
    /// Desktop clients up to 0.1.15 show "too many requests" as a sync error,
    /// but retry quietly after 503, so a full line ends in that status.
    pub(crate) async fn acquire(&self, actor_email: &str) -> ApiResult<SyncResponsePermit> {
        let busy = || ApiError::Maintenance("sync is busy; try again shortly".to_string());
        let actor = self.actor_places(actor_email);
        let requests = [&actor.requests, &self.all.requests]
            .map(|requests| requests.clone().try_acquire_owned());
        let [Ok(actor_request), Ok(request)] = requests else {
            return Err(busy());
        };
        let responses = async {
            Ok::<_, AcquireError>([
                actor.responses.clone().acquire_owned().await?,
                self.all.responses.clone().acquire_owned().await?,
            ])
        };
        match tokio::time::timeout(SYNC_RESPONSE_WAIT, responses).await {
            Ok(Ok(responses)) => Ok(SyncResponsePermit {
                _responses: responses,
                _requests: [actor_request, request],
                _actor: actor,
            }),
            _ => Err(busy()),
        }
    }

    /// Permits and waiting requests keep their actor's places alive.
    fn actor_places(&self, actor_email: &str) -> Arc<Places> {
        let mut actors = self.actors.lock().unwrap();
        if let Some(places) = actors.get(actor_email).and_then(Weak::upgrade) {
            return places;
        }
        actors.retain(|_, places| places.strong_count() > 0);
        let places = Places::new(SYNC_RESPONSES_PER_ACTOR, SYNC_REQUESTS_PER_ACTOR);
        actors.insert(actor_email.to_string(), Arc::downgrade(&places));
        places
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[tokio::test(start_paused = true)]
    async fn a_full_line_waits_then_asks_for_a_quiet_retry() {
        let governor = SyncResponseGovernor::default();
        let mut held = Vec::new();
        for _ in 0..SYNC_RESPONSES_PER_ACTOR {
            held.push(governor.acquire("one@example.test").await.unwrap());
        }
        // Other people are not held up by one person's slow downloads.
        assert!(governor.acquire("two@example.test").await.is_ok());

        let error = governor.acquire("one@example.test").await.err().unwrap();
        assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);

        let waiting = tokio::spawn({
            let governor = governor.clone();
            async move { governor.acquire("one@example.test").await.is_ok() }
        });
        tokio::time::sleep(SYNC_RESPONSE_WAIT / 2).await;
        assert!(!waiting.is_finished());
        held.pop();
        assert!(waiting.await.unwrap());

        drop(held);
        assert!(governor.acquire("three@example.test").await.is_ok());
        assert_eq!(governor.actors.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_is_bounded_for_each_person() {
        let governor = SyncResponseGovernor::default();
        let mut held = Vec::new();
        for _ in 0..SYNC_RESPONSES_PER_ACTOR {
            held.push(governor.acquire("one@example.test").await.unwrap());
        }
        let waiting = (SYNC_RESPONSES_PER_ACTOR..SYNC_REQUESTS_PER_ACTOR)
            .map(|_| {
                let governor = governor.clone();
                tokio::spawn(async move { governor.acquire("one@example.test").await.is_ok() })
            })
            .collect::<Vec<_>>();
        tokio::task::yield_now().await;

        let started = tokio::time::Instant::now();
        assert!(governor.acquire("one@example.test").await.is_err());
        assert_eq!(started.elapsed(), Duration::ZERO, "refused without waiting");
        assert!(governor.acquire("two@example.test").await.is_ok());

        for request in waiting {
            assert!(!request.await.unwrap());
        }
        held.pop();
        assert!(governor.acquire("one@example.test").await.is_ok());
    }
}
