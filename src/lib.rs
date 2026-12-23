//! Flat facade over the workspace crates used by the binaries.

pub use shinu_core::{
    DEFAULT_ROOT, Error, FC_SNAPSHOT_VERSION, FC_URL, FC_VERSION, GUEST_BLOCKED_CIDRS, Image,
    KERNEL_URL, MAX_UPLOAD_BYTES, ReadySpec, Result, USAGE_SAMPLE_SECS, VSOCK_SSH_PORT,
    VSOCK_VNC_PORT, assets_dir, avail_bytes, base_path, btrfs, cache_dir, chown_tree, ckpt_image,
    ckpt_key, ckpt_mem, ckpt_state, env_u32, firecracker_bin, init_daemon_layout, init_layout,
    is_blocked_guest_destination, is_rfc1918, jailer_bin, job_log_path, jobs_dir, kernel_path,
    migrate_base, parse_ipv4, parse_ipv4_cidr, parse_net_base, require_firecracker_build,
    resolve_root, shell_quote, shell_quote_word, space_image, vm_dir, vsock_helper,
};

// Keep the hash implementation private; expose only helpers used by callers.
pub use shinu_crypto::{auth, sha256_hex, token};

pub use shinu_store::{
    blocking_references, detach_children, find, find_ckpt, is_referenced, log_chain, quota,
    reflog_entries, registry, state,
};

pub use shinu_image::{BaseConfig, ensure_assets, ensure_base, repair_base_resolv};

pub use shinu_proto::{http, proto};

pub use shinu_vm::{
    NetConfig, NetSpec, VmConfig, exec_in_vm, net_slot, net_spec, parse_net_allow, tap_name, vm,
    vm_config_json,
};
/// Connect to a Firecracker vsock UDS and consume only its handshake line.
///
/// The reply is read one byte at a time because buffering can consume the
/// first payload bytes that follow the newline.
pub fn vsock_connect(uds: &std::path::Path, port: u16) -> Result<std::os::unix::net::UnixStream> {
    use std::io::{Read, Write};

    let mut stream = std::os::unix::net::UnixStream::connect(uds)?;
    writeln!(stream, "CONNECT {port}")?;
    stream.flush()?;

    let mut reply = [0u8; 64];
    let mut reply_len = 0;
    let mut byte = [0u8; 1];
    loop {
        if reply_len >= reply.len() {
            return Err(Error::Invalid(format!(
                "vsock connect refused for {} port {port}: handshake too long",
                uds.display()
            )));
        }
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(Error::Invalid(format!(
                    "vsock connect refused for {} port {port}: EOF during handshake",
                    uds.display()
                )));
            }
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                reply[reply_len] = byte[0];
                reply_len += 1;
            }
            Err(error) => return Err(error.into()),
        }
    }
    if !reply[..reply_len].starts_with(b"OK ") {
        return Err(Error::Invalid(format!(
            "vsock connect refused for {} port {port}: {}",
            uds.display(),
            String::from_utf8_lossy(&reply[..reply_len]).trim()
        )));
    }
    Ok(stream)
}

/// Relay bytes bidirectionally between a VNC client `TcpStream` and an upstream stream.
///
/// Uses a 100 ms read timeout on `client_reader` and an `AtomicBool` stop flag so neither
/// socket performs a half-close, which Firecracker's vsock multiplexer cannot represent
/// without tearing down both directions.
pub fn bridge_vnc_streams<R, W>(
    client_writer: &mut std::net::TcpStream,
    mut client_reader: std::net::TcpStream,
    mut upstream_reader: R,
    mut upstream_writer: W,
) where
    R: std::io::Read,
    W: std::io::Write + Send + 'static,
{
    use std::io::{ErrorKind, Read, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;
    use std::time::Duration;

    let stop_client_reader = Arc::new(AtomicBool::new(false));
    let stop_client_reader_thread = Arc::clone(&stop_client_reader);
    let client_thread = thread::spawn(move || {
        // A timeout lets the copy stop after upstream closes without
        // half-closing either socket, which Firecracker's multiplexer cannot
        // represent without tearing down the opposite direction.
        if client_reader
            .set_read_timeout(Some(Duration::from_millis(100)))
            .is_err()
        {
            return;
        }
        let mut buffer = [0u8; 64 * 1024];
        loop {
            match client_reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if upstream_writer.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
                {
                    if stop_client_reader_thread.load(Ordering::Acquire) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut buffer = [0u8; 64 * 1024];
    loop {
        match upstream_reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if client_writer.write_all(&buffer[..count]).is_err() {
                    break;
                }
            }
        }
    }
    stop_client_reader.store(true, Ordering::Release);
    let _ = client_thread.join();
}

#[cfg(test)]
mod tests {
    use super::{bridge_vnc_streams, vsock_connect};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use uuid::Uuid;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback tcp listener");
        let addr = listener.local_addr().expect("read loopback addr");
        let client = TcpStream::connect(addr).expect("connect loopback tcp");
        let (server, _) = listener.accept().expect("accept loopback tcp");
        (client, server)
    }

    #[test]
    fn vsock_handshake_leaves_payload_for_caller() {
        let path = std::env::temp_dir().join(format!("shinu-vsock-{}", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).expect("bind test vsock");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept test vsock");
            let mut request = String::new();
            BufReader::new(&mut stream)
                .read_line(&mut request)
                .expect("read connect request");
            assert_eq!(request, "CONNECT 2223\n");
            stream
                .write_all(b"OK 1\nRFB 003.008\n")
                .expect("write test payload");
        });
        let mut stream = vsock_connect(&path, 2223).expect("connect test vsock");
        let mut payload = [0u8; 12];
        stream
            .read_exact(&mut payload)
            .expect("read payload after handshake");
        assert_eq!(&payload, b"RFB 003.008\n");
        server.join().expect("join test vsock");
        std::fs::remove_file(path).expect("remove test vsock");
    }

    #[test]
    fn bridge_vnc_streams_relays_tcp_and_unix_bidirectionally() {
        let (mut client_end, mut bridge_client) = tcp_pair();
        let (bridge_upstream, mut upstream_end) =
            UnixStream::pair().expect("create unix stream pair");
        let bridge_client_reader = bridge_client.try_clone().expect("clone client stream");
        let bridge_upstream_writer = bridge_upstream.try_clone().expect("clone upstream stream");

        let (done_tx, done_rx) = mpsc::channel();
        let bridge = thread::spawn(move || {
            bridge_vnc_streams(
                &mut bridge_client,
                bridge_client_reader,
                bridge_upstream,
                bridge_upstream_writer,
            );
            let _ = done_tx.send(());
        });

        // Upstream -> client
        upstream_end
            .write_all(b"RFB 003.008\n")
            .expect("write upstream greeting");
        let mut greeting = [0u8; 12];
        client_end
            .read_exact(&mut greeting)
            .expect("read greeting at client");
        assert_eq!(&greeting, b"RFB 003.008\n");

        // Pause longer than the 100 ms client read timeout to verify polling continues.
        thread::sleep(Duration::from_millis(150));

        // Client -> upstream
        client_end
            .write_all(b"RFB 003.008\n")
            .expect("write client reply");
        let mut reply = [0u8; 12];
        upstream_end
            .read_exact(&mut reply)
            .expect("read client reply at upstream");
        assert_eq!(&reply, b"RFB 003.008\n");

        drop(upstream_end);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("bridge exits after upstream closes");
        bridge.join().expect("join bridge thread");
    }

    #[test]
    fn bridge_vnc_streams_relays_tcp_and_tcp_bidirectionally() {
        let (mut client_end, mut bridge_client) = tcp_pair();
        let (bridge_upstream, mut upstream_end) = tcp_pair();
        let bridge_client_reader = bridge_client.try_clone().expect("clone client stream");
        let bridge_upstream_writer = bridge_upstream.try_clone().expect("clone upstream stream");

        let (done_tx, done_rx) = mpsc::channel();
        let bridge = thread::spawn(move || {
            bridge_vnc_streams(
                &mut bridge_client,
                bridge_client_reader,
                bridge_upstream,
                bridge_upstream_writer,
            );
            let _ = done_tx.send(());
        });

        client_end
            .write_all(b"client-to-upstream")
            .expect("write client payload");
        let mut from_client = [0u8; 18];
        upstream_end
            .read_exact(&mut from_client)
            .expect("read client payload");
        assert_eq!(&from_client, b"client-to-upstream");

        upstream_end
            .write_all(b"upstream-to-client")
            .expect("write upstream payload");
        let mut from_upstream = [0u8; 18];
        client_end
            .read_exact(&mut from_upstream)
            .expect("read upstream payload");
        assert_eq!(&from_upstream, b"upstream-to-client");

        drop(upstream_end);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("bridge exits after tcp upstream closes");
        bridge.join().expect("join bridge thread");
    }

    #[test]
    fn bridge_vnc_streams_exits_cleanly_when_upstream_closes_while_client_idle() {
        let (_client_end, mut bridge_client) = tcp_pair();
        let (bridge_upstream, upstream_end) = UnixStream::pair().expect("create unix stream pair");
        let bridge_client_reader = bridge_client.try_clone().expect("clone client stream");
        let bridge_upstream_writer = bridge_upstream.try_clone().expect("clone upstream stream");

        let (done_tx, done_rx) = mpsc::channel();
        let bridge = thread::spawn(move || {
            bridge_vnc_streams(
                &mut bridge_client,
                bridge_client_reader,
                bridge_upstream,
                bridge_upstream_writer,
            );
            let _ = done_tx.send(());
        });

        drop(upstream_end);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("bridge worker exits cleanly on upstream EOF");
        bridge.join().expect("join bridge thread");
    }

    #[test]
    fn bridge_vnc_streams_exits_when_client_closes() {
        let (client_end, mut bridge_client) = tcp_pair();
        let (bridge_upstream, mut upstream_end) =
            UnixStream::pair().expect("create unix stream pair");
        let bridge_client_reader = bridge_client.try_clone().expect("clone client stream");
        let bridge_upstream_writer = bridge_upstream.try_clone().expect("clone upstream stream");

        let (done_tx, done_rx) = mpsc::channel();
        let bridge = thread::spawn(move || {
            bridge_vnc_streams(
                &mut bridge_client,
                bridge_client_reader,
                bridge_upstream,
                bridge_upstream_writer,
            );
            let _ = done_tx.send(());
        });

        drop(client_end);

        // Once the client closes, upstream writes fail against the closed client socket
        // and terminate the bridge without hanging.
        let mut exited = false;
        for _ in 0..20 {
            if done_rx.try_recv().is_ok() {
                exited = true;
                break;
            }
            if upstream_end.write_all(b"ping").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        if !exited {
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("bridge did not exit after client closed");
        }
        bridge.join().expect("join bridge thread");
    }
}
