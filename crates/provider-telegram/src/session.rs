//! A linked session as one short text, kept in the keychain.
//!
//! Only the home datacenter and the datacenters with an authorization key
//! are kept (no peer cache, no update state): ~350 bytes per key in base64,
//! small enough for every keychain (Windows limits secrets to 2560 bytes).

use grammers_session::storages::MemorySession;
use grammers_session::types::DcOption;
use grammers_session::{Session, SessionData};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

const VERSION: u8 = 1;
/// Primary datacenters (the only ones a user session lives in).
const DC_IDS: std::ops::RangeInclusive<i32> = 1..=5;

/// Encodes the parts of `session` needed to stay logged in.
pub fn encode_session(session: &MemorySession) -> Option<String> {
    let home = session.home_dc_id().ok()?;
    let mut out = vec![VERSION];
    out.extend_from_slice(&home.to_le_bytes());
    let dcs: Vec<DcOption> = DC_IDS
        .filter_map(|id| session.dc_option(id).ok().flatten())
        .filter(|dc| dc.auth_key.is_some())
        .collect();
    out.push(dcs.len() as u8);
    for dc in dcs {
        out.extend_from_slice(&dc.id.to_le_bytes());
        out.extend_from_slice(&dc.ipv4.ip().octets());
        out.extend_from_slice(&dc.ipv4.port().to_le_bytes());
        out.extend_from_slice(&dc.ipv6.ip().octets());
        out.extend_from_slice(&dc.ipv6.port().to_le_bytes());
        out.extend_from_slice(dc.auth_key.as_ref()?);
    }
    Some(data_encoding::BASE64.encode(&out))
}

/// The opposite of [`encode_session`]. `None` (or a damaged value) starts
/// from a fresh, unlinked session.
pub fn decode_session(text: Option<&str>) -> MemorySession {
    let mut data = SessionData::default();
    if let Some(parsed) = text.and_then(parse) {
        data.home_dc = parsed.0;
        for dc in parsed.1 {
            data.dc_options.insert(dc.id, dc);
        }
    }
    MemorySession::from(data)
}

fn parse(text: &str) -> Option<(i32, Vec<DcOption>)> {
    let bytes = data_encoding::BASE64.decode(text.trim().as_bytes()).ok()?;
    let mut r = Reader(&bytes);
    if r.u8()? != VERSION {
        return None;
    }
    let home = r.i32()?;
    let n = r.u8()?;
    let mut dcs = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let id = r.i32()?;
        let v4: [u8; 4] = r.take(4)?.try_into().ok()?;
        let p4 = r.u16()?;
        let v6: [u8; 16] = r.take(16)?.try_into().ok()?;
        let p6 = r.u16()?;
        let key: [u8; 256] = r.take(256)?.try_into().ok()?;
        dcs.push(DcOption {
            id,
            ipv4: SocketAddrV4::new(Ipv4Addr::from(v4), p4),
            ipv6: SocketAddrV6::new(Ipv6Addr::from(v6), p6, 0, 0),
            auth_key: Some(key),
        });
    }
    (r.0.is_empty() && DC_IDS.contains(&home)).then_some((home, dcs))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip() {
        let s = decode_session(None);
        assert!(encode_session(&s).is_some());
        let mut dc = s.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([7u8; 256]);
        s.set_dc_option(&dc).await.unwrap();
        s.set_home_dc_id(4).await.unwrap();
        let text = encode_session(&s).unwrap();
        assert!(text.len() < 600, "{}", text.len());
        let back = decode_session(Some(&text));
        assert_eq!(back.home_dc_id().unwrap(), 4);
        assert_eq!(back.dc_option(4).unwrap().unwrap(), dc);
        // datacenters without a key keep their defaults
        assert!(back.dc_option(1).unwrap().unwrap().auth_key.is_none());
    }

    #[test]
    fn damaged_is_fresh() {
        let s = decode_session(Some("not base64 !"));
        assert!((1..=5).all(|i| s.dc_option(i).unwrap().unwrap().auth_key.is_none()));
        let s = decode_session(Some(&data_encoding::BASE64.encode(&[1, 9, 0, 0, 0, 0])));
        assert_ne!(s.home_dc_id().unwrap(), 9);
    }
}
