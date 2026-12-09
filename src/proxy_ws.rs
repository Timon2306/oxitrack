//! Built-in WebSocket bypass without VPN or external proxy server (`wss://kws{dc}.web.telegram.org/apiws`).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, pki_types::ServerName};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

static BRIDGE: Mutex<Option<u16>> = Mutex::new(None);
const FALLBACK_IP: Ipv4Addr = Ipv4Addr::new(149, 154, 167, 220);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CHUNK: usize = 64 * 1024;
const IP_FIRST: Duration = Duration::from_secs(3);

pub fn local_url() -> Option<String> {
    let mut bridge = BRIDGE.lock().ok()?;
    if let Some(port) = *bridge {
        return Some(format!("socks5://127.0.0.1:{port}"));
    }
    let socket = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    socket.set_nonblocking(true).ok()?;
    let port = socket.local_addr().ok()?.port();
    let listener = TcpListener::from_std(socket).ok()?;
    *bridge = Some(port);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = serve(client).await;
            });
        }
        if let Ok(mut bridge) = BRIDGE.lock() {
            *bridge = None;
        }
    });
    Some(format!("socks5://127.0.0.1:{port}"))
}

async fn serve(mut client: TcpStream) -> io::Result<()> {
    client.set_nodelay(true)?;
    let mut greeting = [0u8; 2];
    client.read_exact(&mut greeting).await?;
    if greeting[0] != 5 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not SOCKS5"));
    }
    let mut methods = vec![0u8; greeting[1] as usize];
    client.read_exact(&mut methods).await?;
    client.write_all(&[5, 0]).await?;

    let mut request = [0u8; 4];
    client.read_exact(&mut request).await?;
    let ip: Option<IpAddr> = match request[3] {
        1 => {
            let mut ip = [0u8; 4];
            client.read_exact(&mut ip).await?;
            Some(Ipv4Addr::from(ip).into())
        }
        4 => {
            let mut ip = [0u8; 16];
            client.read_exact(&mut ip).await?;
            Some(Ipv6Addr::from(ip).into())
        }
        3 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            client.read_exact(&mut name).await?;
            None
        }
        _ => {
            client.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Ok(());
        }
    };
    let mut port = [0u8; 2];
    client.read_exact(&mut port).await?;
    if request[1] != 1 {
        client.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Ok(());
    }
    let dc = ip.and_then(dc_of).unwrap_or(2);

    let ws = match tokio::time::timeout(CONNECT_TIMEOUT, open(dc)).await {
        Ok(Ok(ws)) => ws,
        _ => {
            client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Ok(());
        }
    };
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    relay(client, ws, dc).await
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;

async fn relay(client: TcpStream, ws: Ws, dc: i16) -> io::Result<()> {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut ws_write, mut ws_read) = ws.split();

    let upstream = async {
        let mut buf = vec![0u8; CHUNK];
        let mut filled = 0;
        while filled < 64 {
            let n = client_read.read(&mut buf[filled..]).await?;
            if n == 0 {
                return Ok::<(), io::Error>(());
            }
            filled += n;
        }
        let head: &mut [u8; 64] = (&mut buf[..64]).try_into().expect("64 bytes");
        set_dc(head, dc);
        ws_write.send(Message::binary(buf[..filled].to_vec())).await.map_err(io::Error::other)?;
        loop {
            let n = client_read.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            ws_write.send(Message::binary(buf[..n].to_vec())).await.map_err(io::Error::other)?;
        }
        let _ = ws_write.close().await;
        Ok(())
    };
    let downstream = async {
        while let Some(message) = ws_read.next().await {
            match message.map_err(io::Error::other)? {
                Message::Binary(data) => client_write.write_all(&data).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        client_write.shutdown().await
    };
    tokio::select! {
        result = upstream => result,
        result = downstream => result,
    }
}

fn host(dc: i16) -> String {
    format!("kws{}.web.telegram.org", dc.unsigned_abs())
}

async fn open(dc: i16) -> io::Result<Ws> {
    let host = host(dc);
    let by_ip = async {
        let tcp = TcpStream::connect((FALLBACK_IP, 443)).await?;
        handshake(&host, tcp).await
    };
    if let Ok(Ok(ws)) = tokio::time::timeout(IP_FIRST, by_ip).await {
        return Ok(ws);
    }
    let tcp = TcpStream::connect((host.as_str(), 443)).await?;
    handshake(&host, tcp).await
}

async fn handshake(host: &str, tcp: TcpStream) -> io::Result<Ws> {
    tcp.set_nodelay(true)?;
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let tls = TlsConnector::from(tls_config()).connect(name, tcp).await?;
    let mut request = format!("wss://{host}/apiws").into_client_request().map_err(io::Error::other)?;
    request.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("binary"));
    let (ws, _) = tokio_tungstenite::client_async(request, tls).await.map_err(io::Error::other)?;
    Ok(ws)
}

#[allow(deprecated)]
pub(crate) fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("ring supports the default versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

fn dc_of(ip: IpAddr) -> Option<i16> {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            match (a, b, c) {
                (149, 154, 175) => Some(if d < 100 || d >= 200 { 1 } else { 3 }),
                (149, 154, 167) => Some(if (90..150).contains(&d) { 4 } else { 2 }),
                (149, 154, 164..=166) => Some(4),
                (91, 108, 56..=59) => Some(5),
                (91, 108, 4..=7) => Some(4),
                (91, 108, 8..=11) => Some(3),
                (91, 108, 12..=15) => Some(1),
                (91, 108, 16..=19) => Some(2),
                (95, 161, 76) => Some(2),
                _ => None,
            }
        }
        IpAddr::V6(ip) => {
            let group = ip.segments()[3];
            let dc = (group & 0x000f) as i16;
            ((group & 0xfff0) == 0xf000 && (1..=5).contains(&dc)).then_some(dc)
        }
    }
}

fn set_dc(head: &mut [u8; 64], dc: i16) {
    let mut keystream = [0u8; 64];
    grammers_crypto::ObfuscatedCipher::new(head).encrypt(&mut keystream);
    let mut plain = [0u8; 8];
    for i in 0..8 {
        plain[i] = head[56 + i] ^ keystream[56 + i];
    }
    plain[4..6].copy_from_slice(&dc.to_le_bytes());
    for i in 0..8 {
        head[56 + i] = plain[i] ^ keystream[56 + i];
    }
}

pub(crate) async fn probe() -> io::Result<()> {
    let mut ws = open(2).await?;
    let _ = ws.close(None).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dc_mapping() {
        assert_eq!(dc_of("149.154.167.51".parse().unwrap()), Some(2));
        assert_eq!(dc_of("149.154.175.53".parse().unwrap()), Some(1));
    }
}
