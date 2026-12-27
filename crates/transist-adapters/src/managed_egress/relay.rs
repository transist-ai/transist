// SPDX-License-Identifier: MPL-2.0
//! Bounded, bidirectional forwarding for an established tunnel.

use std::io;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep_until};

const BUFFER_SIZE: usize = 8 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Forward both streams until both peers close their write sides or the tunnel is idle.
/// Dropping the future closes both streams.
pub(super) async fn relay(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    relay_with_idle(client, upstream, IDLE_TIMEOUT).await
}

async fn relay_with_idle(
    client: impl AsyncRead + AsyncWrite,
    upstream: impl AsyncRead + AsyncWrite,
    idle: Duration,
) -> io::Result<()> {
    let (client_read, client_write) = tokio::io::split(client);
    let (upstream_read, upstream_write) = tokio::io::split(upstream);
    let last_activity = Mutex::new(Instant::now());
    let idle_timer = async {
        loop {
            let deadline = *last_activity.lock().unwrap() + idle;
            sleep_until(deadline).await;
            if Instant::now() >= *last_activity.lock().unwrap() + idle {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "tunnel idle"));
            }
        }
    };
    let forward = async {
        tokio::try_join!(
            copy_direction(client_read, upstream_write, &last_activity),
            copy_direction(upstream_read, client_write, &last_activity),
        )?;
        Ok(())
    };

    tokio::select! {
        biased;
        result = idle_timer => result,
        result = forward => result,
    }
}

async fn copy_direction(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    last_activity: &Mutex<Instant>,
) -> io::Result<()> {
    let mut buffer = [0; BUFFER_SIZE];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            return writer.shutdown().await;
        }
        *last_activity.lock().unwrap() = Instant::now();

        // Finish writing this buffer before reading more from this peer.
        let mut pending = &buffer[..count];
        while !pending.is_empty() {
            let written = writer.write(pending).await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            *last_activity.lock().unwrap() = Instant::now();
            pending = &pending[written..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    const TEST_LIMIT: Duration = Duration::from_secs(5);

    async fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        (peer, socket)
    }

    #[tokio::test]
    async fn managed_broker_relay_forwards_both_directions() {
        let (mut client, relay_client) = tcp_pair().await;
        let (mut upstream, relay_upstream) = tcp_pair().await;
        timeout(TEST_LIMIT, async {
            let (result, ()) = tokio::join!(relay(relay_client, relay_upstream), async {
                client.write_all(b"request").await.unwrap();
                upstream.write_all(b"reply").await.unwrap();

                let mut request = [0; 7];
                let mut reply = [0; 5];
                upstream.read_exact(&mut request).await.unwrap();
                client.read_exact(&mut reply).await.unwrap();
                assert_eq!(&request, b"request");
                assert_eq!(&reply, b"reply");

                client.shutdown().await.unwrap();
                upstream.shutdown().await.unwrap();
            });
            result.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn managed_broker_relay_preserves_half_close() {
        let (mut client, relay_client) = tcp_pair().await;
        let (mut upstream, relay_upstream) = tcp_pair().await;
        timeout(TEST_LIMIT, async {
            let (result, ()) = tokio::join!(relay(relay_client, relay_upstream), async {
                client.write_all(b"request").await.unwrap();
                client.shutdown().await.unwrap();

                let mut request = Vec::new();
                upstream.read_to_end(&mut request).await.unwrap();
                assert_eq!(request, b"request");

                upstream.write_all(b"reply after EOF").await.unwrap();
                upstream.shutdown().await.unwrap();
                let mut reply = Vec::new();
                client.read_to_end(&mut reply).await.unwrap();
                assert_eq!(reply, b"reply after EOF");
            });
            result.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn managed_broker_relay_backpressure_leaves_reverse_direction_open() {
        let (client, relay_client) = tokio::io::duplex(32);
        let (mut upstream, relay_upstream) = tokio::io::duplex(32);
        let (mut client_read, mut client_write) = tokio::io::split(client);
        let data = vec![42; BUFFER_SIZE * 2];
        timeout(TEST_LIMIT, async {
            let (result, ()) = tokio::join!(
                relay_with_idle(relay_client, relay_upstream, IDLE_TIMEOUT),
                async {
                    let send = async {
                        client_write.write_all(&data).await.unwrap();
                        client_write.shutdown().await.unwrap();
                    };
                    tokio::pin!(send);
                    assert!(
                        timeout(Duration::from_millis(25), &mut send).await.is_err(),
                        "the write finished before the upstream read"
                    );

                    upstream.write_all(b"reply").await.unwrap();
                    upstream.shutdown().await.unwrap();
                    let mut reply = Vec::new();
                    client_read.read_to_end(&mut reply).await.unwrap();
                    assert_eq!(reply, b"reply");

                    let mut received = Vec::new();
                    let ((), read) = tokio::join!(send, upstream.read_to_end(&mut received));
                    read.unwrap();
                    assert_eq!(received, data);
                }
            );
            result.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn managed_shutdown_relay_idle_closes_both_streams() {
        let (mut client, relay_client) = tcp_pair().await;
        let (mut upstream, relay_upstream) = tcp_pair().await;
        timeout(TEST_LIMIT, async {
            let error = relay_with_idle(relay_client, relay_upstream, Duration::from_millis(25))
                .await
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(upstream.read(&mut [0]).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }
}
