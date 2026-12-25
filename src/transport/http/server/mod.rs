mod hiddenlink_connection;
mod router;
mod server_connection;

use std::collections::HashMap;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::net::SocketAddr;

use async_trait::async_trait;
use itertools::Itertools;
use log::{trace, info, error};
use nix::sys::resource::Resource;
use prometheus_client::encoding::DescriptorEncoder;
use prometheus_client::metrics::gauge::Gauge;
use rustls::ClientConfig;
use serde::{Serialize, Deserialize};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use validator::Validate;

use crate::core::{GenericResult, EmptyResult};
use crate::metrics::{self, TransportLabels};
use crate::transport::{Transport, TransportDirection, MeteredTransport};
use crate::transport::connections::TransportConnections;
use crate::transport::http::server::hiddenlink_connection::HiddenlinkConnection;
use crate::transport::http::server::router::{AuthenticationFailures, TunnelProtocolSpec, UpstreamsConfig};
use crate::transport::http::server::server_connection::ServerConnection;
use crate::transport::http::tls::{self, TlsDomains, TlsDomainConfig};
use crate::transport::stat::TransportConnectionStat;
use crate::tunnel::Tunnel;

#[derive(Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HttpServerTransportConfig {
    bind_address: SocketAddr,

    default_domain: TlsDomainConfig,
    #[serde(default)]
    additional_domains: Vec<TlsDomainConfig>,

    #[validate(nested)]
    upstreams: UpstreamsConfig,
}

pub struct HttpServerTransport {
    name: String,
    labels: TransportLabels,

    domains: Arc<TlsDomains>,
    auth_failures: Arc<AuthenticationFailures>,
    routing_rules: Arc<Vec<TunnelProtocolSpec>>,

    upstreams: Arc<UpstreamsConfig>,
    tls_client_config: Arc<ClientConfig>,

    proxied_connections_count: Arc<Gauge>,
    proxied_connections_semaphore: Arc<Semaphore>,

    connections: Arc<Mutex<HiddenlinkConnections>>,
}

impl HttpServerTransport {
    pub async fn new(name: &str, config: &HttpServerTransportConfig, tunnel: Arc<Tunnel>) -> GenericResult<Arc<dyn MeteredTransport>> {
        let labels = metrics::transport_labels(name);
        let domains = Arc::new(TlsDomains::new(&config.default_domain, &config.additional_domains)?);

        let roots = tls::load_roots().map_err(|e| format!(
            "Failed to load root certificates: {e}"))?;

        let tls_client_config = Arc::new(ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth());

        let (max_open_files, _hard_limit) = nix::sys::resource::getrlimit(Resource::RLIMIT_NOFILE).map_err(|e| format!(
            "Failed to obtain max open files limit: {e}"))?;

        let max_proxied_connections = std::cmp::min(
            (max_open_files / 2).try_into().unwrap(),
            Semaphore::MAX_PERMITS
        );

        let listener = TcpListener::bind(config.bind_address).await.map_err(|e| format!(
            "Failed to bind to {}: {e}", config.bind_address))?;

        let transport = Arc::new(HttpServerTransport{
            name: name.to_owned(),
            labels,

            domains,
            auth_failures: Arc::new(AuthenticationFailures::new(name)),
            routing_rules: Arc::new(config.upstreams.as_routing_rules()?),

            upstreams: Arc::new(config.upstreams.clone()),
            tls_client_config,

            proxied_connections_count: Arc::new(Gauge::default()),
            proxied_connections_semaphore: Arc::new(Semaphore::new(max_proxied_connections)),

            connections: Default::default(),
        });

        info!("[{}] Listening on {} with {} proxied connections limit.",
            transport.name, config.bind_address, max_proxied_connections);

        {
            let transport = transport.clone();
            tokio::spawn(async move {
                transport.handle(listener, tunnel).await;
            });
        }

        Ok(transport)
    }

    async fn handle(&self, listener: TcpListener, tunnel: Arc<Tunnel>) {
        loop {
            let proxied_connection_permit = self.proxied_connections_semaphore.clone().acquire_owned().await.unwrap();

            let accept_result = listener.accept().await.and_then(|(connection, peer_addr)| {
                let local_addr = connection.local_addr()?;
                Ok((connection, peer_addr, local_addr))
            });

            let (connection, peer_addr, local_addr) = match accept_result {
                Ok(result) => result,
                Err(err) => {
                    if err.kind() == ErrorKind::ConnectionAborted {
                        trace!("[{}] Unable to accept a connection: it has been aborted.", self.name);
                    } else {
                        error!("[{}] Failed to accept a connection: {}.", self.name, err)
                    }
                    continue;
                },
            };

            trace!("[{}] Connection accepted from {}.", self.name, peer_addr);

            let tunnel = tunnel.clone();
            let server_name = self.name.clone();
            let connections = self.connections.clone();
            let proxied_connections = self.proxied_connections_count.clone();

            let server_connection = ServerConnection::new(
                peer_addr, local_addr, self.domains.clone(), self.auth_failures.clone(), self.routing_rules.clone(),
                self.upstreams.clone(), self.tls_client_config.clone());

            proxied_connections.inc();
            tokio::spawn(async move {
                let result = server_connection.handle(connection).await;

                proxied_connections.dec();
                drop(proxied_connection_permit);

                let Some(request) = result else {
                    return
                };

                let stat = connections.lock().unwrap().stat.entry(request.name.clone()).or_insert_with(|| {
                    Arc::new(TransportConnectionStat::new(&server_name, &request.name))
                }).clone();

                let connection = Arc::new(HiddenlinkConnection::new(
                    request.name, request.flags, request.preread_data, request.connection, stat,
                ));

                if !connections.lock().unwrap().active.add(connection.clone()) {
                    trace!("[{}] Replacing the previous hiddenlink connection with the new one.", connection.name());
                }

                connection.handle(tunnel).await;
                connections.lock().unwrap().active.remove(connection);
            });
        }
    }
}

#[async_trait]
impl Transport for HttpServerTransport {
    fn name(&self) -> &str {
        &self.name
    }

    fn direction(&self) -> TransportDirection {
        TransportDirection::all()
    }

    fn connected(&self) -> bool {
        let mut directions = TransportDirection::empty();

        for connection in self.connections.lock().unwrap().active.iter() {
            if connection.connected() {
                directions |= connection.direction();
            }
        }

        directions.contains(self.direction())
    }

    fn ready_for_sending(&self) -> bool {
        self.connections.lock().unwrap().active.ready_for_sending()
    }

    fn collect(&self, encoder: &mut DescriptorEncoder) -> std::fmt::Result {
        metrics::collect_metric(
            encoder, "open_proxied_connections", "The number of currently open proxied connections",
            self.proxied_connections_count.as_ref())?;

        metrics::collect_metric(
            encoder, "authentication_failures", "Tunnel authentication failures",
            &self.auth_failures.family)?;

        let (connections, stats) = {
            let connections = self.connections.lock().unwrap();
            (
                connections.active.iter().cloned().collect_vec(),
                connections.stat.values().cloned().collect_vec(),
            )
        };

        for stat in stats {
            stat.collect(encoder)?;
        }

        for connection in connections {
            connection.collect(encoder)?;
        }

        Ok(())
    }

    async fn send(&self, packet: &mut [u8]) -> EmptyResult {
        let connection = self.connections.lock().unwrap().active.select(packet).ok_or(
            "There is no open connections")?;

        trace!("Sending the packet via {}...", connection.name());

        Ok(connection.send(packet).await.map_err(|e| format!(
            "{}: {e}", connection.name()))?)
    }
}

impl MeteredTransport for HttpServerTransport {
    fn labels(&self) -> &TransportLabels {
        &self.labels
    }
}

#[derive(Default)]
struct HiddenlinkConnections {
    active: TransportConnections<HiddenlinkConnection>,
    stat: HashMap<String, Arc<TransportConnectionStat>>,
}