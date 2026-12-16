use alloc::{collections::BTreeSet, sync::Arc, vec};
use core::{
    net::{IpAddr, SocketAddr},
    ops::RangeInclusive,
};

use bytes::Bytes;
use smoltcp::{iface::SocketHandle, socket::udp, wire::IpVersion};

use crate::{
    netcore,
    netcore::command::{
        Error, Response,
        udp::{Binding, Command as UdpCommand, Response as UdpResponse},
    },
};

impl netcore::Netstack {
    // ThinkTerm (UDP lifetime): drain even when the normal command
    // channel was full and could not carry the optional wakeup.
    pub(crate) fn drain_udp_closes(&mut self) {
        while let Ok(handle) = self.udp_closes.1.try_recv() {
            self.socket_set.remove(handle);
        }
    }

    fn bind_udp(
        &mut self,
        ip: IpAddr,
        ports: RangeInclusive<u16>,
        offset: u32,
        remote: Option<SocketAddr>,
    ) -> Response {
        // Selection and socket creation happen in the same command. Only
        // removal from the real socket set makes a port available again.
        self.drain_udp_closes();
        let low = *ports.start();
        let count = ports.len() as u32;
        if count == 0 {
            return Response::Error(Error::no_local_port());
        }
        let start = offset % count;
        let taken: BTreeSet<u16> = self
            .socket_set
            .iter()
            .filter_map(|(_, socket)| {
                let smoltcp::socket::Socket::Udp(socket) = socket else {
                    return None;
                };
                let local = socket.endpoint();
                local
                    .addr
                    .is_none_or(|addr| {
                        let addr = IpAddr::from(addr);
                        ip.is_unspecified() || addr.is_unspecified() || addr == ip
                    })
                    .then_some(local.port)
            })
            .collect();
        let port = (0..count)
            .map(|n| low + ((start + n) % count) as u16)
            .find(|port| *port != 0 && !taken.contains(port));
        let Some(port) = port else {
            return Response::Error(Error::no_local_port());
        };
        let local = SocketAddr::new(ip, port);
        let mut sock = udp::Socket::new(self.udp_buffer(), self.udp_buffer());
        sock.bind(local).unwrap();
        let handle = self.socket_set.add(sock);
        let live = remote.zip(self.output.as_ref()).map(|(remote, output)| {
            let live = Arc::new(());
            output(crate::StackOutput::UdpClient(
                local,
                remote,
                Arc::downgrade(&live),
            ));
            live
        });
        let binding = Binding {
            handle,
            closes: self.udp_closes.0.clone(),
            wake: self.command_tx.downgrade(),
            live,
        };
        UdpResponse::Bound {
            local,
            handle,
            binding,
        }
        .into()
    }

    /// Process a UDP socket command.
    #[tracing::instrument(skip_all, fields(?handle, ?cmd), level = "debug")]
    pub(crate) fn process_udp(
        &mut self,
        cmd: UdpCommand,
        handle: Option<SocketHandle>,
    ) -> Response {
        match cmd {
            UdpCommand::Bind { endpoint } => {
                if endpoint.port() == 0 {
                    tracing::error!(?endpoint, "udp bind: zero port");
                    return Response::Error(Error::unaddressable());
                }

                self.bind_udp(endpoint.ip(), endpoint.port()..=endpoint.port(), 0, None)
            }
            UdpCommand::BindIn {
                ip,
                ports,
                offset,
                remote,
            } => self.bind_udp(ip, ports, offset, remote),
            UdpCommand::Send { endpoint, buf } => {
                let handle = handle.unwrap();

                let sock = self.socket_set.get_mut::<udp::Socket>(handle);
                let sock_is_v4 = sock
                    .endpoint()
                    .addr
                    .is_some_and(|ep| ep.version() == IpVersion::Ipv4);

                if endpoint.is_ipv4() != sock_is_v4 {
                    return Response::Error(Error::wrong_ip_version());
                }

                if buf.len() > sock.payload_send_capacity() {
                    tracing::error!(
                        len = buf.len(),
                        socket_capacity = sock.payload_send_capacity(),
                        "requested message size overflows socket capacity",
                    );

                    return Response::Error(Error::big_packet());
                }

                match sock.send_slice(&buf, endpoint) {
                    Ok(_n) => Response::Ok,
                    // This means that the _current_ buffer is too full, but since we checked if we
                    // had send capacity, it should be available in the future, so just punt and
                    // wouldblock until then.
                    Err(udp::SendError::BufferFull) => Response::WouldBlock {
                        command: UdpCommand::Send { buf, endpoint }.into(),
                        handle: Some(handle),
                    },
                    Err(udp::SendError::Unaddressable) => {
                        tracing::error!(?endpoint, "invalid endpoint");
                        Response::Error(Error::unaddressable())
                    }
                }
            }
            UdpCommand::Recv { max_len } => {
                let sock = self
                    .socket_set
                    .get_mut::<udp::Socket>(unwrap_handle!(handle));

                match sock.recv() {
                    Ok((b, meta)) => {
                        let mut len = b.len();
                        let mut truncated = None;

                        if let Some(max_len) = max_len {
                            let max_len = max_len.get();

                            if len > max_len {
                                truncated = Some(len);
                                tracing::warn!(len, max_len, "udp read truncated");
                            }

                            len = max_len.min(len);
                        }

                        UdpResponse::RecvFrom {
                            remote: SocketAddr::new(meta.endpoint.addr.into(), meta.endpoint.port),
                            buf: Bytes::copy_from_slice(&b[..len]),
                            truncated,
                        }
                        .into()
                    }
                    Err(udp::RecvError::Exhausted) => Response::WouldBlock {
                        command: UdpCommand::Recv { max_len }.into(),
                        handle,
                    },
                    Err(udp::RecvError::Truncated) => {
                        // this can't occur for recv() as we have a view into the backing
                        // socketbuffer storage. truncated only occurs for recv_slice().
                        unreachable!()
                    }
                }
            }
            UdpCommand::Reap => {
                self.drain_udp_closes();
                Response::Ok
            }
        }
    }

    fn udp_buffer(&self) -> udp::PacketBuffer<'static> {
        udp::PacketBuffer::new(
            vec![udp::PacketMetadata::EMPTY; self.config.udp_message_count],
            vec![0; self.config.udp_buffer_size],
        )
    }
}

// ThinkTerm (UDP lifetime)
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CreateSocket, HasChannel, netcore::Config, netsock::UdpSocket};
    use core::task::{Context, Poll, Waker};
    use smoltcp::time::Instant;

    fn stack() -> netcore::Netstack {
        netcore::Netstack::new(
            Config {
                command_channel_capacity: Some(128),
                ..Config::default()
            },
            Instant::ZERO,
        )
    }

    fn bind(stack: &mut netcore::Netstack, at: SocketAddr) -> Result<UdpSocket, Error> {
        let channel = stack.command_channel();
        let mut bind = core::pin::pin!(channel.udp_bind(at));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(bind.as_mut().poll(&mut cx).is_pending());
        stack.process_cmds();
        let Poll::Ready(result) = bind.as_mut().poll(&mut cx) else {
            panic!("bind did not complete");
        };
        result
    }

    #[test]
    fn a_full_command_queue_cannot_lose_a_udp_close() {
        let mut stack = stack();
        let at = "100.64.0.1:60000".parse().unwrap();
        let socket = bind(&mut stack, at).unwrap();
        for _ in 0..128 {
            stack
                .request_nonblocking(
                    None,
                    netcore::stack_control::Command::SetIps {
                        new_ips: vec![at.ip()],
                    },
                )
                .unwrap();
        }
        assert!(stack.command_rx.is_full());
        drop(socket);
        stack.process_cmds();
        let _replacement = bind(&mut stack, at).unwrap();
        assert_eq!(stack.socket_set.iter().count(), 1);
    }

    #[test]
    fn an_unclaimed_udp_bind_is_reclaimed_before_rebinding() {
        let mut stack = stack();
        let at = "[fd00::1]:60000".parse().unwrap();
        {
            let channel = stack.command_channel();
            let mut pending = core::pin::pin!(channel.udp_bind(at));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            stack.process_cmds();
            assert_eq!(stack.socket_set.iter().count(), 1);
            // Drop the future with its successful reply still in the channel.
        }
        let _replacement = bind(&mut stack, at).unwrap();
        assert_eq!(stack.socket_set.iter().count(), 1);
        assert!(bind(&mut stack, at).is_err(), "a live UDP port was reused");
    }

    #[test]
    fn wildcard_and_specific_binds_cannot_share_a_udp_port() {
        let mut stack = stack();
        let any = "0.0.0.0:60000".parse().unwrap();
        let local = "100.64.0.1:60000".parse().unwrap();
        for (first, second) in [(any, local), (local, any)] {
            let held = bind(&mut stack, first).unwrap();
            assert_eq!(
                bind(&mut stack, second).unwrap_err(),
                Error::no_local_port()
            );
            drop(held);
        }
    }

    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn only_a_client_announces_its_peer_and_only_while_bound() {
        let (mut stack, _pipe) = crate::piped(Config::default());
        let (send, recv) = flume::unbounded();
        stack.set_ordered_output(move |event| drop(send.send(event)));
        let channel = stack.command_channel();
        let task = stack.spawn_tokio();
        let ip = "100.64.0.1".parse().unwrap();
        let remote = "100.64.0.2:60000".parse().unwrap();
        let _listener = channel
            .udp_bind_in(ip, 60000..=60001, 0, None)
            .await
            .unwrap();
        assert!(recv.is_empty());
        let client = channel
            .udp_bind_in(ip, 60000..=60001, 0, Some(remote))
            .await
            .unwrap();
        let crate::StackOutput::UdpClient(local, peer, live) = recv.try_recv().unwrap() else {
            panic!("missing outbound UDP registration")
        };
        assert_eq!(local, client.local_addr());
        assert_eq!(peer, remote);
        assert_eq!(live.strong_count(), 1);
        drop(client);
        // No poll of the stack is needed to revoke return traffic.
        assert_eq!(live.strong_count(), 0);
        task.abort();
    }

    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn recycled_udp_port_receives_data_after_a_saturated_close() {
        use crate::netcore::NetstackControl;
        let (a, b) = crate::piped_pair(Config {
            command_channel_capacity: Some(128),
            ..Config::default()
        });
        let (near, far) = (a.command_channel(), b.command_channel());
        let (a, b) = (a.spawn_tokio(), b.spawn_tokio());
        let local: SocketAddr = "100.64.0.1:60000".parse().unwrap();
        let remote: SocketAddr = "100.64.0.2:51234".parse().unwrap();
        near.set_ips([local.ip()]).await.unwrap();
        far.set_ips([remote.ip()]).await.unwrap();
        let client = far.udp_bind(remote).await.unwrap();
        let server = near.udp_bind(local).await.unwrap();
        // No yield on this current-thread runtime until the queue is full
        // and the old socket has been dropped.
        for _ in 0..128 {
            near.request_nonblocking(
                None,
                netcore::stack_control::Command::SetIps {
                    new_ips: vec![local.ip()],
                },
            )
            .unwrap();
        }
        assert!(near.upgrade().unwrap().is_full());
        drop(server);
        let replacement = near
            .udp_bind_in(local.ip(), 60000..=60000, 0, None)
            .await
            .unwrap();
        client.send_to(local, b"delivered").await.unwrap();
        let (source, data) = tokio::time::timeout(
            core::time::Duration::from_secs(2),
            replacement.recv_from_bytes(),
        )
        .await
        .expect("the leaked socket swallowed the packet")
        .unwrap();
        assert_eq!(source, remote);
        assert_eq!(&data[..], b"delivered");
        a.abort();
        b.abort();
    }
}
