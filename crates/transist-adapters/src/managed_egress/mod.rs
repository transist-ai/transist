// SPDX-License-Identifier: MPL-2.0
//! Attempt-scoped broker for process and MCP invocations.

mod address;
#[cfg(test)]
mod broker_tests;
mod connect;
#[cfg(test)]
mod connect_tests;
mod destination;
pub(crate) mod execution;
#[cfg(all(
    test,
    any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64"))
))]
mod execution_tests;
mod hello;
#[cfg(all(
    test,
    any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64"))
))]
mod orphan_tests;
mod relay;
#[cfg(test)]
mod shutdown_tests;
mod tunnel;
#[cfg(test)]
mod tunnel_tests;

use destination::Network;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tunnel::Failure;

const CAPACITY: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Closed,
    Armed,
    Revoked,
}

/// Attempt totals. Connection indexes refer to the kernel's sorted pairs.
#[derive(Default, Clone, Debug)]
pub(crate) struct Stats {
    pub(crate) connected: Vec<u64>,
    pub(crate) authority: u64,
    pub(crate) hello: u64,
    pub(crate) address: u64,
    pub(crate) limit: u64,
    pub(crate) complete: bool,
    pub(crate) transport_failed: bool,
    pub(crate) policy_denied: bool,
}

impl Stats {
    fn record(&mut self, failure: Failure) {
        match failure {
            Failure::Rejected(reason) => {
                self.authority += 1;
                // A local process that does not know this attempt's credentials
                // cannot override a successful action by sending junk to its port.
                self.policy_denied |= reason == connect::Reject::Authority;
            }
            Failure::Hello => {
                self.hello += 1;
                self.policy_denied = true;
            }
            Failure::Address => {
                self.address += 1;
                self.policy_denied = true;
            }
            Failure::Limit => {
                self.limit += 1;
                self.transport_failed = true;
            }
            Failure::Transport => self.transport_failed = true,
        }
    }
}

struct Attempt<N> {
    live: Arc<OnceLock<LiveCheck>>,
    password: String,
    pairs: Vec<(String, u16)>,
    network: N,
    stats: Arc<Mutex<Stats>>,
}

type LiveCheck = Box<dyn Fn() -> io::Result<bool> + Send + Sync>;

impl<N> Attempt<N> {
    fn live(&self) -> io::Result<bool> {
        self.live.get().map_or(Ok(true), |check| check())
    }
}

/// The adapter retains the reservation through child teardown. Revocation
/// joins the reactor thread and drops all workers, including DNS drivers.
pub(crate) struct Broker {
    live: Arc<OnceLock<LiveCheck>>,
    reservation: TcpListener,
    phase: watch::Sender<Phase>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    stats: Arc<Mutex<Stats>>,
    deadline: Option<Instant>,
}

impl std::fmt::Debug for Broker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Broker").finish_non_exhaustive()
    }
}

impl Broker {
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn for_teardown_test(listener: TcpListener) -> Self {
        Self::start(
            listener,
            "a".repeat(64),
            vec![("api.example.test".into(), 443)],
            None,
            destination::HostNetwork,
        )
        .unwrap()
    }

    /// Start a closed broker on the exact listener reserved by the sandbox.
    fn start(
        listener: TcpListener,
        password: String,
        pairs: Vec<(String, u16)>,
        deadline: Option<Instant>,
        network: impl Network,
    ) -> io::Result<Self> {
        if listener.local_addr()?.ip() != Ipv4Addr::LOCALHOST || pairs.is_empty() {
            return Err(io::Error::other("invalid managed listener or policy"));
        }
        listener.set_nonblocking(true)?;
        let reservation = listener.try_clone()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _context = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (phase, receiver) = watch::channel(Phase::Closed);
        let stats = Arc::new(Mutex::new(Stats {
            connected: vec![0; pairs.len()],
            ..Stats::default()
        }));
        let live = Arc::new(OnceLock::new());
        let attempt = Arc::new(Attempt {
            live: live.clone(),
            password,
            pairs,
            network,
            stats: stats.clone(),
        });
        let state = phase.clone();
        let worker = thread::Builder::new()
            .name("transist-egress".into())
            .spawn(move || {
                let result = runtime.block_on(serve(listener, receiver, &attempt, deadline));
                state.send_replace(Phase::Revoked);
                let mut stats = attempt.stats.lock().unwrap_or_else(|e| e.into_inner());
                stats.complete = result.is_ok();
                stats.transport_failed |= result.is_err();
            })?;
        Ok(Self {
            live,
            reservation,
            phase,
            worker: Mutex::new(Some(worker)),
            stats,
            deadline,
        })
    }

    /// Enable exactly once, immediately before sending the invoke or tools/call.
    pub(crate) fn arm(&self) -> io::Result<()> {
        if let Some(check) = self.live.get()
            && !check()?
        {
            return Err(io::Error::other("managed child no longer active"));
        }
        let armed = self.phase.send_if_modified(|phase| {
            if *phase != Phase::Closed || self.deadline.is_some_and(|end| end <= Instant::now()) {
                return false;
            }
            // Discard requests queued during handshake. Bound the work even
            // when another local process keeps connecting to this port.
            for _ in 0..=CAPACITY {
                match self.reservation.accept() {
                    Ok(_) => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        *phase = Phase::Armed;
                        return true;
                    }
                    Err(_) => break,
                }
            }
            false
        });
        if armed {
            Ok(())
        } else {
            Err(io::Error::other("managed broker cannot be armed"))
        }
    }

    /// Close all active connections and wait for every worker. Safe to repeat.
    pub(crate) fn revoke(&self) {
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        self.phase.send_replace(Phase::Revoked);
        if worker.take().is_some_and(|thread| thread.join().is_err()) {
            let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
            stats.transport_failed = true;
            stats.complete = false;
        }
        // A TCP handshake may have completed before the reactor polled accept.
        // Close queued clients but keep the port bound until the child is gone.
        // Never let a peer flooding the listener delay teardown indefinitely.
        #[cfg(unix)]
        for _ in 0..libc::SOMAXCONN {
            if self.reservation.accept().is_err() {
                break;
            }
        }
    }

    /// Copy the host's counters. Only a joined broker has complete evidence.
    pub(crate) fn snapshot(&self) -> Stats {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.revoke();
    }
}

async fn serve<N: Network>(
    listener: tokio::net::TcpListener,
    mut phase: watch::Receiver<Phase>,
    attempt: &Arc<Attempt<N>>,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let mut tasks = JoinSet::new();
    let expiry = async {
        match deadline {
            Some(end) => tokio::time::sleep_until(end.into()).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(expiry);
    let intake = phase.clone();
    // A descendant can keep stdout open after the leader exits. Close existing
    // streams even if neither the adapter nor a client is making progress.
    let mut lifecycle = tokio::time::interval(std::time::Duration::from_millis(10));
    lifecycle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut expiry => break Ok(()),
            _ = lifecycle.tick(), if attempt.live.get().is_some() => {
                match attempt.live() {
                    Ok(true) => {}
                    Ok(false) => break Ok(()),
                    Err(error) => break Err(error),
                }
            }
            change = phase.changed() => {
                if change.is_err() || *phase.borrow_and_update() == Phase::Revoked {
                    break Ok(());
                }
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if joined.is_err() {
                    break Err(io::Error::other("managed worker failed"));
                }
            }
            incoming = std::future::poll_fn(|cx| {
                // Sample the phase at accept, under the same lock as arm's
                // queue drain. An earlier client must never become authorized.
                let state = intake.borrow();
                listener.poll_accept(cx).map(|result| (result, *state))
            }) => {
                let (client, _) = match incoming.0 {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                if incoming.1 != Phase::Armed {
                    continue;
                }
                match attempt.live() {
                    Ok(true) => {}
                    Ok(false) => break Ok(()),
                    Err(error) => break Err(error),
                }
                if tasks.len() >= CAPACITY {
                    attempt.stats.lock().unwrap().limit += 1;
                    continue;
                }
                tasks.spawn(run_connection(client, attempt.clone(), phase.clone(), deadline));
            }
        }
    };
    tasks.abort_all();
    let mut panicked = false;
    while let Some(joined) = tasks.join_next().await {
        panicked |= joined.is_err_and(|e| e.is_panic());
    }
    if panicked {
        return Err(io::Error::other("managed worker failed"));
    }
    result
}

async fn run_connection<N: Network>(
    mut client: tokio::net::TcpStream,
    attempt: Arc<Attempt<N>>,
    mut phase: watch::Receiver<Phase>,
    deadline: Option<Instant>,
) {
    if *phase.borrow_and_update() != Phase::Armed
        || deadline.is_some_and(|end| end <= Instant::now())
    {
        return;
    }
    let handle = async {
        let upstream = tunnel::establish(
            &mut client,
            &attempt.password,
            &attempt.pairs,
            &attempt.network,
            |index| attempt.stats.lock().unwrap().connected[index] += 1,
        )
        .await?;
        relay::relay(client, upstream).await.map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut {
                Failure::Limit
            } else {
                Failure::Transport
            }
        })
    };
    tokio::select! {
        biased;
        _ = phase.changed() => {}
        result = handle => if let Err(failure) = result {
            attempt.stats.lock().unwrap().record(failure);
        }
    }
}
