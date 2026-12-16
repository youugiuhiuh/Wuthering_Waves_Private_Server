use anyhow::Result;
use rand::RngExt;

use rand::rngs::StdRng;

use super::config::{CLOUDFLARE_ECH_CONFIG, ConfigManager, Proto, XhttpAlpn};
use crate::core::security::acme::AcmeManager;
use crate::core::security::acme::CertPaths;
use crate::core::types::{BatchCreationResult, DnsProvider, IpVersion};

impl ConfigManager {
    pub async fn batch_create_xhttp_reality_enhanced(
        count: usize,
        ip_version: IpVersion,
        prefer_443: bool,
    ) -> Result<BatchCreationResult> {
        let (ip, ipv6) = tokio::join!(
            crate::core::system::SystemMonitor::get_public_ip(),
            crate::core::system::SystemMonitor::get_public_ipv6(),
        );
        let (host, host_secondary) = ConfigManager::resolve_public_hosts(ip_version, ip, ipv6)?;

        let mut rng = rand::make_rng::<StdRng>();
        let geoip = crate::core::network::geoip::GeoIPService::new();

        let (country_code, port_443_available) = tokio::join!(
            geoip.get_country_code(),
            crate::core::system::maintenance::MaintenanceManager::is_tcp_port_available(443),
        );

        let mut selector =
            crate::core::sni::selector::SNISelector::get_for_country(&country_code).await;

        let mut links = Vec::new();
        let mut batch_configs = Vec::new();

        for i in 0..count {
            let (sni, pq_ok, _) = selector.get_next_card();

            let preferred = if prefer_443 && i == 0 && port_443_available {
                Some(443u16)
            } else {
                None
            };
            let (port, uuid, priv_key, pub_key, short_id, sni, email, tag, path) =
                ConfigManager::generate_enhanced_config(
                    &mut rng,
                    sni,
                    i,
                    super::config::Proto::XHTTP,
                    preferred,
                )
                .await?;

            let config = ConfigManager::build_reality_vless_inbound(
                &tag,
                port,
                &uuid,
                &email,
                &sni,
                &pub_key,
                &priv_key,
                &short_id,
                ip_version,
                super::config::Proto::XHTTP,
                path.as_deref(),
                pq_ok,
            );

            batch_configs.push(config);

            let link = ConfigManager::generate_client_link(
                &uuid,
                &host,
                port,
                &sni,
                &pub_key,
                &short_id,
                &email,
                ip_version,
                super::config::Proto::XHTTP,
                path.as_deref(),
                host_secondary.as_deref(),
                pq_ok,
            );
            links.push(link);

            let _ =
                crate::core::system::maintenance::MaintenanceManager::allow_port(port as u16).await;
        }

        ConfigManager::create_standalone_config(batch_configs, links, super::config::Proto::XHTTP)
            .await
    }

    pub async fn batch_create_xhttp_tls_enhanced(
        domain: &str,
        certs: &CertPaths,
        ip_version: IpVersion,
        alpn: XhttpAlpn,
    ) -> Result<BatchCreationResult> {
        let _ = AcmeManager::validate_domain(domain)?;

        let provider = AcmeManager::configured_provider_for_domain(domain)?;
        // H3 is direct-only, so it always prefers UDP 443 regardless of CDN provider.
        const H3_DEFAULT_PORTS: &[u16] = &[443];
        let cdn_ports: &[u16] = match alpn {
            XhttpAlpn::H3 => H3_DEFAULT_PORTS,
            XhttpAlpn::H2 => provider.as_ref().map(|p| p.cdn_ports()).unwrap_or_default(),
        };

        if cdn_ports.is_empty() {
            anyhow::bail!(
                "no CDN provider configured for domain: no Cloudflare or Route53 credentials found"
            );
        }

        let ech_config = xhttp_ech_config(alpn, provider);

        let probe = port_policy(alpn);

        let (decryption, encryption) = ConfigManager::generate_vless_encryption_keys().await?;

        let mut rng = rand::make_rng::<StdRng>();
        let mut links = Vec::new();
        let mut batch_configs = Vec::new();

        for (i, &cdn_port) in cdn_ports.iter().enumerate() {
            let port_free = |p: u16| async move {
                match probe {
                    PortProbe::Tcp => {
                        crate::core::system::maintenance::MaintenanceManager::is_tcp_port_available(
                            p,
                        )
                        .await
                    }
                    PortProbe::Udp => {
                        crate::core::system::maintenance::MaintenanceManager::is_udp_port_available(
                            p,
                        )
                        .await
                    }
                }
            };

            let port: i32 = if port_free(cdn_port).await {
                cdn_port as i32
            } else {
                loop {
                    let p = rng.random_range(10000..60000);
                    if crate::core::xray::port_allocator::PortAllocator::is_port_in_locked_range(p)
                        .await
                    {
                        continue;
                    }
                    if port_free(p).await {
                        break p as i32;
                    }
                }
            };

            let uuid = ConfigManager::generate_wwps_uuid().await?;
            let path = ConfigManager::generate_random_path();

            let (config, link) = ConfigManager::build_tls_xhttp_node_with_alpn(
                i,
                port,
                &uuid,
                domain,
                certs,
                ip_version,
                &path,
                alpn,
                &decryption,
                &encryption,
                ech_config,
            );

            batch_configs.push(config);
            links.push(link);

            let _ = match probe {
                PortProbe::Tcp => {
                    crate::core::system::maintenance::MaintenanceManager::allow_port(port as u16)
                        .await
                }
                PortProbe::Udp => {
                    crate::core::system::maintenance::MaintenanceManager::allow_udp_port(
                        port as u16,
                    )
                    .await
                }
            };
        }

        ConfigManager::create_standalone_config(batch_configs, links, Proto::XHTTP).await
    }
}

/// ECH 只对 Cloudflare 的 H2 TLS 链接下发，H3 与其他 provider 不带。
pub(crate) fn xhttp_ech_config(
    alpn: XhttpAlpn,
    provider: Option<crate::core::types::DnsProvider>,
) -> Option<&'static str> {
    match (alpn, provider) {
        (XhttpAlpn::H2, Some(DnsProvider::Cloudflare)) => Some(CLOUDFLARE_ECH_CONFIG),
        _ => None,
    }
}

/// Port probe/firewall policy: H3 only uses UDP (QUIC); H2 uses TCP only, so an
/// H3 UDP listener on 443 does not push the H2 node onto a random port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PortProbe {
    Tcp,
    Udp,
}

fn port_policy(alpn: XhttpAlpn) -> PortProbe {
    match alpn {
        XhttpAlpn::H2 => PortProbe::Tcp,
        XhttpAlpn::H3 => PortProbe::Udp,
    }
}

#[cfg(test)]
mod tests {
    use crate::core::security::acme::CertPaths;
    use crate::core::types::{DnsProvider, IpVersion};
    use crate::core::xray::config::{ConfigManager, XhttpAlpn};

    const TEST_DECRYPTION: &str = "testdecryptionkey";
    const TEST_ENCRYPTION: &str = "testencryptionkey";

    #[test]
    fn port_policy_matches_alpn_transport() {
        assert_eq!(super::port_policy(XhttpAlpn::H2), super::PortProbe::Tcp);
        assert_eq!(super::port_policy(XhttpAlpn::H3), super::PortProbe::Udp);
    }

    #[test]
    fn ech_config_only_for_cloudflare_h2() {
        assert_eq!(
            super::xhttp_ech_config(XhttpAlpn::H2, Some(DnsProvider::Cloudflare)),
            Some(super::CLOUDFLARE_ECH_CONFIG)
        );
        assert_eq!(
            super::xhttp_ech_config(XhttpAlpn::H2, Some(DnsProvider::Route53)),
            None
        );
        assert_eq!(super::xhttp_ech_config(XhttpAlpn::H2, None), None);
        assert_eq!(
            super::xhttp_ech_config(XhttpAlpn::H3, Some(DnsProvider::Cloudflare)),
            None
        );
    }

    #[test]
    fn build_tls_node_returns_matching_config_and_link() {
        let certs = CertPaths {
            fullchain: "full.pem".into(),
            privkey: "key.pem".into(),
        };
        let (config, link) = ConfigManager::build_tls_xhttp_node(
            0,
            2053,
            "uuid",
            "example.com",
            &certs,
            IpVersion::IPv4,
            "/xhttp_test",
            TEST_DECRYPTION,
            TEST_ENCRYPTION,
            None,
        );
        assert_eq!(config["port"], 2053);
        assert_eq!(config["settings"]["decryption"], TEST_DECRYPTION);
        assert!(link.contains("security=tls"));
        assert!(link.contains("host=example%2Ecom"));
        assert!(link.contains("encryption=testencryptionkey"));
        assert!(!link.contains("encryption=none"));
    }

    /// Cloudflare 只建 443 一个节点。
    ///
    /// 同一域名下 CF 会把流量随机回源到它支持的多个 HTTPS 备用端口之一；
    /// 若服务端也在这些端口上建 inbound，且各自 `path` 不同，CF 会把请求
    /// 甩到 path 不匹配的 inbound，表现为 403 或断连（实测确认过 CF 曾打到
    /// 8443 与 2096）。因此只保留 443，让回源端口唯一。
    #[test]
    fn cloudflare_cdn_ports_each_build_valid_node() {
        let certs = CertPaths {
            fullchain: "full.pem".into(),
            privkey: "key.pem".into(),
        };
        let cdn_ports = DnsProvider::Cloudflare.cdn_ports();
        assert_eq!(cdn_ports, &[443], "Cloudflare 应只产出 443");
        for (i, &port) in cdn_ports.iter().enumerate() {
            let (config, link) = ConfigManager::build_tls_xhttp_node(
                i,
                port as i32,
                "uuid",
                "cdn-test.example.com",
                &certs,
                IpVersion::IPv4,
                "/cdn_test",
                TEST_DECRYPTION,
                TEST_ENCRYPTION,
                None,
            );
            assert_eq!(config["port"], port, "port mismatch for index {i}");
            assert_eq!(config["settings"]["decryption"], TEST_DECRYPTION);
            assert!(
                link.contains("encryption=testencryptionkey"),
                "link missing encryption for port {port}"
            );
            assert!(
                !link.contains("encryption=none"),
                "link should not use encryption=none for port {port}"
            );
            assert!(
                link.contains("security=tls"),
                "link missing tls for port {port}"
            );
            assert!(
                link.contains("@cdn-test.example.com:"),
                "link missing domain for port {port}"
            );
        }
    }

    #[test]
    fn route53_cdn_ports_contains_443() {
        let ports = DnsProvider::Route53.cdn_ports();
        assert_eq!(ports, &[443]);
        assert!(!ports.is_empty());
    }
}
