//! PROXY protocol v2 preamble parsing for the public listener (M12 4.3).
//!
//! The haproxy public entry SNI-dispatches portal and Keycloak connections to
//! the public listener and announces each one with a PROXY v2 header carrying
//! the real client address haproxy observed. [`read_proxy_v2`] reads one
//! preamble from a connection; [`trusted`] decides whether the declared
//! source address belongs to a configured haproxy node. The binary module
//! that serves the listener then injects the declared address as the
//! request's `ConnectInfo`, replacing the haproxy TCP peer in audit and
//! session records. Connections that send nothing valid are closed without a
//! response, so the listener never speaks first.

use crate::config::TrustedCidr;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use tokio::{io::AsyncReadExt, time::timeout};

/// The PROXY protocol v2 signature (section 2.2 of the HAProxy spec).
pub const SIGNATURE: [u8; 12] =
    [0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A];
/// Version 2 with the PROXY command (byte 13 of the fixed header).
const VERSION_PROXY: u8 = 0x21;
/// An address block larger than this is not a real preamble; reject instead
/// of buffering it (haproxy sends 12 or 36 bytes; TLVs may extend the block).
const MAX_ADDRESS_BLOCK: usize = 512;
/// How long a connection may take to present its preamble.
const PREAMBLE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProxyError {
    #[error("LW_PROXY_PREAMBLE_INVALID")]
    Invalid,
}

/// Parse a complete PROXY v2 preamble (16-byte fixed header plus address
/// block) and return the declared source address. Pure: no I/O, no trust
/// decision. Only version 2 with the PROXY command over TCP (AF_INET or
/// AF_INET6, STREAM transport) is valid; LOCAL commands, AF_UNIX, unknown
/// families, UDP and oversized blocks are rejected.
#[must_use]
pub fn parse_proxy_v2(preamble: &[u8]) -> Result<SocketAddr, ProxyError> {
    if preamble.len() < 16 || preamble[..12] != SIGNATURE || preamble[12] != VERSION_PROXY {
        return Err(ProxyError::Invalid);
    }
    let family = preamble[13] >> 4;
    let transport = preamble[13] & 0x0F;
    let length = u16::from_be_bytes([preamble[14], preamble[15]]) as usize;
    if transport != 0x1 || length > MAX_ADDRESS_BLOCK {
        return Err(ProxyError::Invalid);
    }
    let block = preamble.get(16..16 + length).ok_or(ProxyError::Invalid)?;
    match family {
        0x1 => {
            if block.len() < 12 {
                return Err(ProxyError::Invalid);
            }
            let source = IpAddr::V4(Ipv4Addr::new(block[0], block[1], block[2], block[3]));
            let port = u16::from_be_bytes([block[8], block[9]]);
            Ok(SocketAddr::new(source, port))
        }
        0x2 => {
            if block.len() < 36 {
                return Err(ProxyError::Invalid);
            }
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&block[..16]);
            let port = u16::from_be_bytes([block[32], block[33]]);
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(bytes)), port))
        }
        _ => Err(ProxyError::Invalid),
    }
}

/// Read one PROXY v2 preamble from a connection, enforcing the timeout. The
/// fixed header says how many address bytes follow; the block is capped, so a
/// hostile peer cannot make the server buffer without limit.
pub async fn read_proxy_v2<S>(stream: &mut S) -> Result<SocketAddr, ProxyError>
where
    S: AsyncReadExt + Unpin,
{
    let mut head = [0u8; 16];
    timeout(PREAMBLE_TIMEOUT, stream.read_exact(&mut head))
        .await
        .map_err(|_| ProxyError::Invalid)?
        .map_err(|_| ProxyError::Invalid)?;
    let length = u16::from_be_bytes([head[14], head[15]]) as usize;
    if length > MAX_ADDRESS_BLOCK {
        return Err(ProxyError::Invalid);
    }
    let mut block = vec![0u8; length];
    timeout(PREAMBLE_TIMEOUT, stream.read_exact(&mut block))
        .await
        .map_err(|_| ProxyError::Invalid)?
        .map_err(|_| ProxyError::Invalid)?;
    let mut preamble = Vec::with_capacity(16 + length);
    preamble.extend_from_slice(&head);
    preamble.extend_from_slice(&block);
    parse_proxy_v2(&preamble)
}

/// Whether a declared PROXY source address belongs to a trusted haproxy node.
#[must_use]
pub fn trusted(peer: SocketAddr, networks: &[TrustedCidr]) -> bool {
    networks.iter().any(|network| network.contains(peer.ip()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn preamble(command_family: [u8; 2], block: &[u8]) -> Vec<u8> {
        let mut bytes = SIGNATURE.to_vec();
        bytes.extend_from_slice(&command_family);
        bytes.extend_from_slice(&(block.len() as u16).to_be_bytes());
        bytes.extend_from_slice(block);
        bytes
    }

    fn ipv4_block(
        source: [u8; 4],
        destination: [u8; 4],
        source_port: u16,
        destination_port: u16,
    ) -> Vec<u8> {
        let mut block = Vec::new();
        block.extend_from_slice(&source);
        block.extend_from_slice(&destination);
        block.extend_from_slice(&source_port.to_be_bytes());
        block.extend_from_slice(&destination_port.to_be_bytes());
        block
    }

    #[test]
    fn parses_a_valid_ipv4_preamble() {
        let bytes =
            preamble([0x21, 0x11], &ipv4_block([192, 0, 2, 10], [198, 51, 100, 1], 1234, 443));
        assert_eq!(
            parse_proxy_v2(&bytes).unwrap(),
            "192.0.2.10:1234".parse().unwrap()
        );
    }

    #[test]
    fn parses_a_valid_ipv6_preamble() {
        let mut block = vec![0u8; 32];
        // 2001:db8::10 then 2001:db8::1, ports 5678 and 443.
        block[0] = 0x20;
        block[1] = 0x01;
        block[2] = 0x0d;
        block[3] = 0xb8;
        block[15] = 0x10;
        block[16] = 0x20;
        block[17] = 0x01;
        block[18] = 0x0d;
        block[19] = 0xb8;
        block[31] = 0x01;
        block.extend_from_slice(&5678u16.to_be_bytes());
        block.extend_from_slice(&443u16.to_be_bytes());
        let bytes = preamble([0x21, 0x21], &block);
        assert_eq!(
            parse_proxy_v2(&bytes).unwrap(),
            "[2001:db8::10]:5678".parse().unwrap()
        );
    }

    #[test]
    fn rejects_a_wrong_signature() {
        let mut bytes =
            preamble([0x21, 0x11], &ipv4_block([192, 0, 2, 10], [198, 51, 100, 1], 1234, 443));
        bytes[4] ^= 0xFF;
        assert_eq!(parse_proxy_v2(&bytes), Err(ProxyError::Invalid));
    }

    #[test]
    fn rejects_a_truncated_preamble() {
        let bytes =
            preamble([0x21, 0x11], &ipv4_block([192, 0, 2, 10], [198, 51, 100, 1], 1234, 443));
        assert_eq!(parse_proxy_v2(&bytes[..10]), Err(ProxyError::Invalid));
        // The fixed header says 12 address bytes follow; none are present.
        assert_eq!(parse_proxy_v2(&bytes[..16]), Err(ProxyError::Invalid));
    }

    #[test]
    fn rejects_local_command_unix_and_wrong_versions() {
        let block = ipv4_block([192, 0, 2, 10], [198, 51, 100, 1], 1234, 443);
        // LOCAL command (0x20): not a relayed connection.
        assert_eq!(
            parse_proxy_v2(&preamble([0x20, 0x11], &block)),
            Err(ProxyError::Invalid)
        );
        // Version 1 in the version nibble.
        assert_eq!(
            parse_proxy_v2(&preamble([0x11, 0x11], &block)),
            Err(ProxyError::Invalid)
        );
        // AF_UNIX: the platform never announces it.
        assert_eq!(
            parse_proxy_v2(&preamble([0x21, 0x31], &vec![0u8; 216])),
            Err(ProxyError::Invalid)
        );
        // UDP transport: haproxy announces TCP only.
        assert_eq!(
            parse_proxy_v2(&preamble([0x21, 0x12], &block)),
            Err(ProxyError::Invalid)
        );
    }

    #[test]
    fn rejects_an_oversized_address_block() {
        let mut bytes = SIGNATURE.to_vec();
        bytes.extend_from_slice(&[0x21, 0x11]);
        bytes.extend_from_slice(&60_000u16.to_be_bytes());
        assert_eq!(parse_proxy_v2(&bytes), Err(ProxyError::Invalid));
    }

    #[tokio::test]
    async fn reads_a_valid_preamble_from_a_stream() {
        let bytes =
            preamble([0x21, 0x11], &ipv4_block([192, 0, 2, 10], [198, 51, 100, 1], 1234, 443));
        let (mut client, mut server) = tokio::io::duplex(64);
        let (read, write) = tokio::join!(read_proxy_v2(&mut server), client.write_all(&bytes));
        assert!(write.is_ok());
        assert_eq!(read.unwrap(), "192.0.2.10:1234".parse().unwrap());
    }

    #[tokio::test]
    async fn rejects_a_stream_that_sends_nothing() {
        let (client, mut server) = tokio::io::duplex(64);
        drop(client);
        assert_eq!(read_proxy_v2(&mut server).await, Err(ProxyError::Invalid));
    }

    #[test]
    fn trusts_only_configured_networks() {
        let networks: Vec<TrustedCidr> = ["49.52.27.63/32", "49.52.27.97/32"]
            .iter()
            .map(|text| text.parse().unwrap())
            .collect();
        assert!(trusted("49.52.27.63:40000".parse().unwrap(), &networks));
        assert!(!trusted("49.52.27.64:40000".parse().unwrap(), &networks));
        assert!(!trusted("192.0.2.1:40000".parse().unwrap(), &networks));
    }
}
