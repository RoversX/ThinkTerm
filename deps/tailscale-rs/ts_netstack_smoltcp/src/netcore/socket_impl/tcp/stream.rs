use bytes::Bytes;
use smoltcp::{iface::SocketHandle, socket::tcp};

use crate::netcore::{
    Netstack,
    command::{
        Error, Response,
        tcp::stream::{Command as TcpStreamCommand, Response as TcpStreamResponse},
    },
};

impl Netstack {
    /// Process a TCP stream command.
    #[tracing::instrument(skip_all, fields(?cmd, ?handle), level = "debug")]
    pub(crate) fn process_tcp_stream(
        &mut self,
        cmd: TcpStreamCommand,
        handle: Option<SocketHandle>,
    ) -> Response {
        match cmd {
            TcpStreamCommand::Connect {
                remote_endpoint,
                local_endpoint,
                peer,
            } => {
                if remote_endpoint.is_ipv4() != local_endpoint.is_ipv4() {
                    return Response::Error(Error::wrong_ip_version());
                }

                // Only occurs if we're polling a `WouldBlock`.
                if let Some(handle) = handle {
                    return self.check_conn(
                        handle,
                        TcpStreamCommand::Connect {
                            local_endpoint,
                            remote_endpoint,
                            peer,
                        },
                    );
                }

                // ThinkTerm (local ports)
                let Some(local_endpoint) =
                    self.free_local_endpoint(local_endpoint, remote_endpoint)
                else {
                    return Response::Error(Error::no_local_port());
                };

                if peer.is_some() && self.output.is_none() {
                    return Response::Error(Error::invalid_socket_state());
                }
                let mut sock = tcp::Socket::new(self.tcp_buffer(), self.tcp_buffer());
                super::notice_lost_peers(&mut sock); // ThinkTerm (lost peers)
                super::send_at_once(&mut sock); // ThinkTerm (no delay)

                if let Err(e) = sock.connect(self.iface.context(), remote_endpoint, local_endpoint)
                {
                    tracing::error!(error = %e, "tcp connect");
                    return Response::Error(e.into());
                }

                let handle = self.socket_set.add(sock);
                if let Some(identity) = &peer {
                    self.pinned
                        .insert(handle, (local_endpoint, remote_endpoint));
                    self.output.as_ref().unwrap()(crate::StackOutput::Bind(
                        local_endpoint,
                        remote_endpoint,
                        identity.clone(),
                    ));
                }

                Response::WouldBlock {
                    handle: Some(handle),
                    command: TcpStreamCommand::Connect {
                        local_endpoint,
                        remote_endpoint,
                        peer,
                    }
                    .into(),
                }
            }

            TcpStreamCommand::Send { buf } => {
                let handle = handle.unwrap();
                let sock = self.socket_set.get_mut::<tcp::Socket>(handle);

                match sock.send_slice(&buf) {
                    Ok(0) => Response::WouldBlock {
                        handle: Some(handle),
                        command: TcpStreamCommand::Send { buf }.into(),
                    },
                    Ok(n) => TcpStreamResponse::Sent { n }.into(),
                    Err(tcp::SendError::InvalidState) => {
                        tracing::error!(state = %sock.state(), "invalid socket state for send");
                        Response::Error(Error::invalid_socket_state())
                    }
                }
            }

            TcpStreamCommand::Recv { max_len } => {
                let handle = handle.unwrap();
                let sock = self.socket_set.get_mut::<tcp::Socket>(handle);

                match sock.recv(|buf| {
                    let mut len = buf.len();

                    if let Some(max_len) = max_len {
                        len = len.min(max_len);
                    }

                    (len, Bytes::copy_from_slice(&buf[..len]))
                }) {
                    Ok(buf) if buf.is_empty() => Response::WouldBlock {
                        handle: Some(handle),
                        command: TcpStreamCommand::Recv { max_len }.into(),
                    },
                    Ok(buf) => TcpStreamResponse::Recv { buf }.into(),
                    Err(tcp::RecvError::Finished) => TcpStreamResponse::Finished.into(),
                    Err(tcp::RecvError::InvalidState) => {
                        tracing::error!(state = %sock.state(), "invalid socket state for recv");
                        Response::Error(Error::invalid_socket_state())
                    }
                }
            }

            // ThinkTerm (half-close): the caller still owns the handle for reads.
            TcpStreamCommand::ShutdownWrite => {
                self.socket_set
                    .get_mut::<tcp::Socket>(handle.unwrap())
                    .close();
                Response::Ok
            }

            TcpStreamCommand::Close => {
                let handle = handle.unwrap();

                let sock = self.socket_set.get_mut::<tcp::Socket>(handle);
                sock.close();

                self.pending_tcp_closes.push(handle);

                Response::Ok
            }
        }
    }

    /// Drop all TCP sockets that have finished closing.
    #[tracing::instrument(skip_all)]
    pub(crate) fn drain_tcp_closes(&mut self) {
        self.pending_tcp_closes.retain(|&handle| {
            let (state, peer) = {
                let sock = self.socket_set.get::<tcp::Socket>(handle);
                (sock.state(), sock.remote_endpoint())
            };

            // ThinkTerm (listener limits): an aborted socket is CLOSED at once, its RST still to
            // go out with the next egress; smoltcp forgets the peer once it has. Removed before,
            // when that egress could not send yet, it left the far end holding the connection.
            let should_remove = state == tcp::State::Closed && peer.is_none();
            if should_remove {
                self.socket_set.remove(handle);
                if let Some((from, to)) = self.pinned.remove(&handle) {
                    self.output.as_ref().unwrap()(crate::StackOutput::Release(from, to));
                }
            }

            !should_remove
        });
    }

    fn check_conn(&mut self, handle: SocketHandle, orig_cmd: TcpStreamCommand) -> Response {
        let sock = self.socket_set.get_mut::<tcp::Socket>(handle);

        match sock.state() {
            tcp::State::Established => {
                tracing::trace!("connection succeeded");
                // ThinkTerm (local ports): the endpoint the connection went out from, which
                // free_local_endpoint may have moved off the one asked for.
                let local_endpoint = match (sock.local_endpoint(), &orig_cmd) {
                    (Some(local), _) => local.into(),
                    (None, TcpStreamCommand::Connect { local_endpoint, .. }) => *local_endpoint,
                    (None, _) => return Response::Error(Error::invalid_socket_state()),
                };
                // ThinkTerm (cancelled connects). Track ownership across the reply channel.
                let (claim, claimed) = flume::bounded(1);
                self.unclaimed_tcp.push((handle, claimed));
                TcpStreamResponse::Connected {
                    handle,
                    claim,
                    local_endpoint,
                }
                .into()
            }

            tcp::State::SynReceived | tcp::State::SynSent => Response::WouldBlock {
                handle: Some(handle),
                command: orig_cmd.into(),
            },

            _ => {
                tracing::warn!("connecting socket was reset or closed");
                self.pending_tcp_closes.push(handle);
                Response::Error(Error::ConnectionReset)
            }
        }
    }
}
