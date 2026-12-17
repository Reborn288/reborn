//! Separate MTProto sessions for Telegram's media-only datacenter endpoints.

use bytes::Bytes;
use grammers_client::{InvocationError, tl};
use grammers_mtproto::{mtp::Encrypted, transport::Full};
use grammers_mtsender::{Sender, ServerAddr, connect_with_auth};
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{Instant, timeout};

const CONNECTIONS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_IDLE: Duration = Duration::from_secs(30);
const RETRY_DELAY: Duration = Duration::from_secs(15);

type Lanes = [tokio::sync::Mutex<Lane>; CONNECTIONS];

#[derive(Default)]
pub(crate) struct MediaConnections {
    datacenters: Mutex<HashMap<i32, Arc<Lanes>>>,
}

#[derive(Default)]
struct Lane {
    connection: Option<Connection>,
    retry_at: Option<Instant>,
}

struct Connection {
    sender: Sender<Full, Encrypted>,
    address: SocketAddr,
    auth_key: [u8; 256],
    last_used: Instant,
}

impl MediaConnections {
    pub(crate) async fn get_file(
        &self,
        dc: i32,
        address: SocketAddr,
        auth_key: [u8; 256],
        api_id: i32,
        request: &tl::functions::upload::GetFile,
    ) -> Result<Bytes, InvocationError> {
        let lanes = self
            .datacenters
            .lock()
            .map_err(|_| InvocationError::Dropped("media connections lock poisoned"))?
            .entry(dc)
            .or_default()
            .clone();
        let mut lane = lanes[lane_index(request.offset)].lock().await;
        if lane.retry_at.is_some_and(|at| at > Instant::now()) {
            return Err(InvocationError::Dropped("media connection cooling down"));
        }

        // Taking ownership ensures cancellation drops the sender with its pending RPC.
        let mut connection = lane.connection.take().filter(|connection| {
            connection.address == address
                && connection.auth_key == auth_key
                && connection.last_used.elapsed() < MAX_IDLE
        });
        let read = async {
            if let Some(connection) = &mut connection {
                return connection.sender.invoke(request).await;
            }
            let (opened, result) = open_media(address, auth_key, api_id, request).await?;
            connection = Some(opened);
            Ok(result)
        };
        let result = match timeout(REQUEST_TIMEOUT, read).await {
            Ok(Ok(tl::enums::upload::File::File(file))) => Ok(Bytes::from(file.bytes)),
            Ok(Ok(tl::enums::upload::File::CdnRedirect(_))) => {
                Err(InvocationError::Dropped("unexpected Telegram CDN redirect"))
            }
            Ok(Err(err)) => Err(err),
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "telegram media request").into()),
        };
        if result.as_ref().is_err_and(media_can_fallback) {
            lane.retry_at = Some(Instant::now() + RETRY_DELAY);
        } else if (result.is_ok() || matches!(&result, Err(InvocationError::Rpc(_))))
            && let Some(mut connection) = connection
        {
            connection.last_used = Instant::now();
            lane.connection = Some(connection);
        }
        result
    }
}

fn lane_index(offset: i64) -> usize {
    (offset as u64 / crate::CHUNK % CONNECTIONS as u64) as usize
}

pub(crate) fn media_can_fallback(error: &InvocationError) -> bool {
    match error {
        InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_) => {
            true
        }
        InvocationError::Rpc(rpc) => {
            rpc.is("AUTH_KEY_UNREGISTERED")
                || rpc.is("FILE_MIGRATE")
                || rpc.is("CONNECTION_LAYER_INVALID")
        }
        _ => false,
    }
}

async fn open_media(
    address: SocketAddr,
    auth_key: [u8; 256],
    api_id: i32,
    request: &tl::functions::upload::GetFile,
) -> Result<(Connection, tl::enums::upload::File), InvocationError> {
    let mut sender = connect_with_auth(Full::new(), ServerAddr::Tcp { address }, auth_key).await?;
    // Initialize the new MTProto session with its first file RPC.
    let params = grammers_mtsender::ConnectionParams::default();
    let result = sender
        .invoke(&tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id,
                device_model: "Reborn".into(),
                system_version: params.system_version,
                app_version: env!("CARGO_PKG_VERSION").into(),
                system_lang_code: params.system_lang_code,
                lang_pack: String::new(),
                lang_code: params.lang_code,
                proxy: None,
                params: None,
                query: request.clone(),
            },
        })
        .await?;
    let connection = Connection {
        sender,
        address,
        auth_key,
        last_used: Instant::now(),
    };
    Ok((connection, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::sender::RpcError;
    use tokio::net::TcpListener;

    #[test]
    fn adjacent_parts_use_eight_independent_connections() {
        let lanes: Vec<_> = (0..8)
            .map(|part| lane_index(part * crate::CHUNK as i64))
            .collect();
        assert_eq!(lanes, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[tokio::test]
    async fn opens_eight_sockets_while_requests_are_waiting_for_a_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let media = MediaConnections::default();
        let reads = futures::future::join_all((0..CONNECTIONS).map(|part| {
            let media = &media;
            async move {
                let request = tl::functions::upload::GetFile {
                    precise: false,
                    cdn_supported: false,
                    location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                        tl::types::InputDocumentFileLocation {
                            id: 1,
                            access_hash: 0,
                            file_reference: vec![],
                            thumb_size: String::new(),
                        },
                    ),
                    offset: part as i64 * crate::CHUNK as i64,
                    limit: crate::CHUNK as i32,
                };
                assert_eq!(request.offset % (1024 * 1024), 0);
                assert_eq!(request.limit, 1024 * 1024);
                media.get_file(2, address, [7; 256], 1, &request).await
            }
        }));
        let accept = async {
            let mut sockets = Vec::new();
            for _ in 0..CONNECTIONS {
                sockets.push(listener.accept().await.unwrap().0);
            }
            sockets
        };
        timeout(Duration::from_secs(3), async {
            tokio::select! {
                _ = reads => panic!("a request finished before all media sockets connected"),
                sockets = accept => assert_eq!(sockets.len(), CONNECTIONS),
            }
        })
        .await
        .expect("all media sockets should connect in parallel");
    }

    #[test]
    fn rate_limits_and_reference_errors_do_not_switch_transports() {
        for (code, name) in [
            (420, "FLOOD_WAIT"),
            (420, "FLOOD_PREMIUM_WAIT"),
            (400, "FILE_REFERENCE_EXPIRED"),
        ] {
            assert!(!media_can_fallback(&InvocationError::Rpc(RpcError {
                code,
                name: name.into(),
                value: None,
                caused_by: None,
            })));
        }
        assert!(media_can_fallback(
            &io::Error::from(io::ErrorKind::TimedOut).into()
        ));
    }
}
