use std::sync::Arc;

use bytes::{BufMut, BytesMut, buf::Limit};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use serde::{Serialize, Deserialize};
use subtle::ConstantTimeEq;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use validator::Validate;

use crate::core::GenericResult;
use crate::metrics;
use crate::protocols::{self, hiddenlink};
use crate::protocols::http::HttpUpstreamConfig;
use crate::protocols::trojan::{self, TrojanConfig};

#[derive(Clone, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct UpstreamsConfig {
    pub http: HttpUpstreamConfig,

    #[validate(nested)]
    pub trojan: Option<TrojanConfig>,

    #[validate(nested)]
    pub hiddenlink: HiddenlinkConfig,
}

#[derive(Clone, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HiddenlinkConfig {
    #[validate(non_control_character(message = "Secret must not contain control characters"))]
    #[validate(length(min = "protocols::MIN_SECRET_LEN", message = "Secret is too short"))]
    secret: String,
}

impl UpstreamsConfig {
    pub fn as_routing_rules(&self) -> GenericResult<Vec<TunnelProtocolSpec>> {
        let mut routing_rules = vec![TunnelProtocolSpec {
            protocol: TunnelProtocol::Hiddenlink,
            header: hiddenlink::get_secret_header(&self.hiddenlink.secret),
            extra_capacity: hiddenlink::STATIC_HEADER_SIZE,
        }];

        if let Some(trojan) = self.trojan.as_ref() {
            routing_rules.extend(trojan.passwords.iter().map(|password| {
                TunnelProtocolSpec {
                    protocol: TunnelProtocol::Trojan,
                    header: trojan::get_secret_header(password),
                    extra_capacity: 0,
                }
            }));
        }

        for rule in &routing_rules {
            if rule.header.iter().position(|&b| b == PROTOCOL_HEADER_END_MARKER) != Some(rule.header.len() - 1) {
                return Err!("Got an unexpected tunnel protocol spec")
            }
        }

        Ok(routing_rules)
    }
}

#[derive(Clone, Copy)]
pub enum TunnelProtocol {
    Hiddenlink,
    Trojan,
}

pub struct TunnelProtocolSpec {
    protocol: TunnelProtocol,
    header: Vec<u8>,
    extra_capacity: usize,
}

// New line character is a safe delimiter which is reliable for HTTP/1.X and even for HTTP/2
const PROTOCOL_HEADER_END_MARKER: u8 = b'\n';

pub struct Router<'a> {
    buf: Limit<BytesMut>,
    specs: &'a Vec<TunnelProtocolSpec>,
    auth_failures: Arc<AuthenticationFailures>,
}

impl<'a> Router<'a> {
    pub fn new(specs: &'a Vec<TunnelProtocolSpec>, auth_failures: Arc<AuthenticationFailures>) -> Router<'a> {
        let buf_size = specs.iter().map(|spec| {
            spec.header.len() + spec.extra_capacity
        }).max().unwrap_or(0);

        Router {
            buf: BytesMut::with_capacity(buf_size).limit(buf_size),
            specs,
            auth_failures,
        }
    }

    // The best strategy here in terms of cloaking is to do an early return on first non-matching byte (or ideally even
    // mirror all of them to the upstream) – to be able to simulate the real nginx behavior (it parses the request in
    // state machine and immediately returns an HTTP error – for example when you just started to type an invalid method
    // name), but it's very insecure because in this case an attacker can guess our secret symbol by symbol via various
    // other signals like a difference in request deadlines on our and upstream side with M x N (not M ** N) complexity,
    // which is completely achievable.
    //
    // So we mustn't do the routing decision at least until we read all the secret. This reveals us as a some reverse
    // proxy over nginx (which is actually not that bad) and we have two options here:
    // 1. Always read the whole first line until \n or EOF.
    // 2. Always read up to max secret length or \n or EOF.
    //
    // The first one is better because it doesn't reveal secret length, but the second one is simpler. Since secret
    // length doesn't give anything to the attacker in our case, we use the second one.
    pub async fn route(mut self, connection: &mut TlsStream<TcpStream>) -> GenericResult<(Option<(TunnelProtocol, usize)>, BytesMut)> {
        loop {
            let old_size = self.buf.get_ref().len();
            if connection.read_buf(&mut self.buf).await? == 0 {
                return Ok((None, self.buf.into_inner()));
            }

            let buf = self.buf.get_ref();
            let Some(line_size) = buf[old_size..].iter()
                .position(|&b| b == PROTOCOL_HEADER_END_MARKER)
                .map(|index| old_size + index + 1)
            else {
                continue;
            };

            for spec in self.specs {
                let header_size = spec.header.len();
                if line_size == header_size && buf[..line_size].ct_eq(&spec.header).into() {
                    return Ok((Some((spec.protocol, header_size)), self.buf.into_inner()));
                }
            }

            if trojan::matches(&buf) {
                self.auth_failures.trojan.inc();
            } else if hiddenlink::matches(&buf) {
                self.auth_failures.hiddenlink.inc();
            }

            return Ok((None, self.buf.into_inner()));
        }
    }
}

pub struct AuthenticationFailures {
    pub family: Family<[(&'static str, String); 2], Counter>,
    hiddenlink: Counter,
    trojan: Counter,
}

impl AuthenticationFailures {
    pub fn new(transport: &str) -> AuthenticationFailures {
        let family = Family::default();
        let counter = |protocol: &str| family.get_or_create_owned(&[
            (metrics::TRANSPORT_LABEL, transport.to_owned()),
            (metrics::PROTOCOL_LABEL, protocol.to_owned()),
        ]);

        AuthenticationFailures {
            hiddenlink: counter("hiddenlink"),
            trojan: counter("trojan"),
            family,
        }
    }
}