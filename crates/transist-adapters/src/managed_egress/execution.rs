// SPDX-License-Identifier: MPL-2.0
//! Own the native sandbox and the broker across one APP or MCP exchange.

use super::{Broker, Stats, destination::HostNetwork};
use crate::active_invocation::LocalProcess;
use crate::filesystem_sandbox::{ManagedSandbox, SandboxContext, prepare_managed_sandbox};
use crate::*;
use std::borrow::Cow;
use std::io;
use std::net::TcpListener;
use transist_core::ports::{
    ActiveRecordPort, ManagedBackend, ManagedDenials, ManagedEgressEvidence, ManagedPairCount,
};
use transist_protocol::FilesystemPolicy;

pub(crate) trait LocalAdapter: ExecutionPort {
    fn execute_local(
        &self,
        invocation: &ExecutionInvocation,
        session: &mut Session,
    ) -> Result<ExecutionResult>;
}

type Start = Box<dyn FnOnce(TcpListener, Option<Instant>) -> io::Result<(Broker, String)>>;

/// Ordinary execution has no start callback, listener, or credential.
#[derive(Default)]
pub(crate) struct Session {
    start: Option<Start>,
    sandbox: Option<ManagedSandbox>,
    broker: Option<Arc<Broker>>,
    redactions: Vec<String>,
}

pub(crate) fn execute(
    adapter: &impl LocalAdapter,
    invocation: &ExecutionInvocation,
    permit: ManagedEgressPermit,
) -> Result<ManagedExecutionResult> {
    if !permit.matches(&invocation.request) || !adapter.supports_managed_execution(permit.adapter())
    {
        bail!(MANAGED_EGRESS_UNAVAILABLE_MESSAGE);
    }
    let pairs = permit.pairs().to_vec();
    let password = permit.password().to_owned();
    run(
        adapter,
        invocation,
        pairs,
        password,
        move |port| permit.proxy_url(port),
        HostNetwork,
    )
}

#[cfg(test)]
pub(super) fn execute_fixture(
    adapter: &impl LocalAdapter,
    invocation: &ExecutionInvocation,
    password: &str,
    network: impl super::destination::Network,
) -> Result<ManagedExecutionResult> {
    let policy = network_policy_from_request(&invocation.request)
        .map_err(anyhow::Error::msg)?
        .context("missing test policy")?;
    let password = password.to_owned();
    run(
        adapter,
        invocation,
        policy.managed_pairs(),
        password.clone(),
        move |port| format!("http://transist:{password}@127.0.0.1:{port}"),
        network,
    )
}

fn run(
    adapter: &impl LocalAdapter,
    invocation: &ExecutionInvocation,
    pairs: Vec<(String, u16)>,
    password: String,
    proxy_url: impl FnOnce(u16) -> String + 'static,
    network: impl super::destination::Network,
) -> Result<ManagedExecutionResult> {
    let timer = InvocationTimer::new();
    let approved = pairs.clone();
    let mut session = Session {
        redactions: vec![password.clone(), format!("transist:{password}")],
        start: Some(Box::new(move |listener, deadline| {
            let url = proxy_url(listener.local_addr()?.port());
            let broker = Broker::start(listener, password, approved, deadline, network)?;
            Ok((broker, url))
        })),
        sandbox: None,
        broker: None,
    };
    let response = adapter.execute_local(invocation, &mut session);
    let request = &invocation.request;
    let stats = session.finish(pairs.len());
    let mut result = response.unwrap_or_else(|_| {
        failure_result(
            request,
            CanonicalErrorCode::TransportError,
            "managed adapter exchange failed",
            String::new(),
            Some(2),
            timer.snapshot(),
        )
    });
    if result.status == "success" && (stats.policy_denied || stats.transport_failed) {
        let (code, message) = if stats.policy_denied {
            (
                CanonicalErrorCode::PolicyDenied,
                "managed egress denied the tunnel",
            )
        } else {
            (
                CanonicalErrorCode::TransportError,
                "managed egress transport failed",
            )
        };
        result = failure_result(
            request,
            code,
            message,
            String::new(),
            Some(2),
            result.timing,
        );
    }
    Redactor::from_secrets(session.redactions.iter().map(String::as_str))
        .redact_execution_result(&mut result);
    Ok(ManagedExecutionResult {
        result,
        evidence: ManagedEgressEvidence {
            backend: if cfg!(target_os = "macos") {
                ManagedBackend::SandboxExec
            } else {
                ManagedBackend::Bwrap
            },
            connected_by_pair: pairs
                .into_iter()
                .zip(stats.connected)
                .map(|((host, port), connections)| ManagedPairCount {
                    host,
                    port,
                    connections,
                })
                .collect(),
            denied_by_reason: ManagedDenials {
                authority: stats.authority,
                hello: stats.hello,
                address: stats.address,
                limit: stats.limit,
            },
            complete: stats.complete,
        },
    })
}

impl Session {
    pub(crate) fn managed(&self) -> bool {
        self.broker.is_some()
    }

    pub(crate) fn plan(
        &mut self,
        filesystem: &FilesystemPolicy,
        network: &NetworkPolicy,
        context: &SandboxContext,
        entrypoint: &PluginEntrypoint,
        action: &ActionDescriptor,
    ) -> Result<SandboxPlan, String> {
        if self.start.is_none() {
            return build_sandbox_plan(filesystem, network, context);
        }
        if preflight::declares_proxy_env(entrypoint, action) {
            return Err("managed_egress_invalid: proxy variable is reserved".into());
        }
        let (plan, sandbox) = prepare_managed_sandbox(filesystem, network, context)?;
        self.sandbox = Some(sandbox);
        Ok(plan)
    }

    fn start(&mut self, listener: TcpListener, deadline: Option<Instant>) -> io::Result<String> {
        let start = self
            .start
            .take()
            .ok_or_else(|| io::Error::other("broker already started"))?;
        let (broker, url) = start(listener, deadline)?;
        self.broker = Some(Arc::new(broker));
        self.redactions.push(url.clone());
        Ok(url)
    }

    /// macOS owns the listener before spawn. Linux supplies it during handoff.
    pub(crate) fn before_spawn(
        &mut self,
        command: &mut Command,
        deadline: Option<Instant>,
    ) -> Result<()> {
        if let Some(sandbox) = &self.sandbox {
            preflight::strip_probe_proxy_env(command);
            if let Some(listener) = sandbox.reserved_listener()? {
                let url = self.start(listener, deadline)?;
                command.env("HTTPS_PROXY", &url).env("https_proxy", &url);
            }
        }
        Ok(())
    }

    /// Bind cancellation and the leader lifetime before any protocol exchange.
    /// Only the post-spawn copy used for diagnostics sees the extra redactions.
    pub(crate) fn attach<'a>(
        &mut self,
        child: Arc<Mutex<Child>>,
        invocation: &'a ExecutionInvocation,
        records: &Arc<dyn ActiveRecordPort>,
        deadline: Instant,
    ) -> Result<(LocalProcess, Cow<'a, ExecutionInvocation>)> {
        let mut process = LocalProcess::new(child.clone())?;
        let Some(sandbox) = self.sandbox.take() else {
            return Ok((process, Cow::Borrowed(invocation)));
        };
        let request = &invocation.request;
        let setup = (|| -> Result<()> {
            let expiry = (request.adapter_kind == AdapterKind::Mcp).then_some(deadline);
            sandbox.finish_invocation(deadline, |listener| self.start(listener, expiry))?;
            let broker = self.broker.as_ref().context("missing managed broker")?;
            process.attach_broker(broker.clone());
            let pid = child.lock().unwrap_or_else(|e| e.into_inner()).id();
            #[cfg(target_os = "linux")]
            let leader = os_process::PidFd::open(pid)?;
            let records = records.clone();
            let root = record_state::run_root_for_request(request);
            let id = request.invoke_id.clone();
            broker
                .live
                .set(Box::new(move || {
                    #[cfg(target_os = "linux")]
                    let exited = leader.has_exited()?;
                    #[cfg(target_os = "macos")]
                    let exited = os_process::child_exited_unreaped(pid)?;
                    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                    let exited = true;
                    Ok(!exited && !records.cancel_sentinel_exists(&root, &id))
                }))
                .map_err(|_| anyhow!("managed lifetime already bound"))?;
            Ok(())
        })();
        if let Err(error) = setup {
            self.revoke();
            process.terminate(Duration::ZERO)?;
            return Err(error);
        }
        let mut diagnostic = invocation.clone();
        for (index, value) in self.redactions.iter().enumerate() {
            diagnostic
                .secret_values
                .insert(format!("\0managed-{index}"), value.clone());
        }
        Ok((process, Cow::Owned(diagnostic)))
    }

    pub(crate) fn arm(&self) -> io::Result<()> {
        if let Some(broker) = &self.broker {
            broker.arm()?;
        }
        Ok(())
    }

    pub(crate) fn revoke(&self) {
        if let Some(broker) = &self.broker {
            broker.revoke();
        }
    }

    fn finish(&self, count: usize) -> Stats {
        self.revoke();
        // A setup failure before the broker exists is a known zero.
        self.broker.as_ref().map_or_else(
            || Stats {
                connected: vec![0; count],
                complete: true,
                ..Stats::default()
            },
            |broker| broker.snapshot(),
        )
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.revoke();
    }
}
