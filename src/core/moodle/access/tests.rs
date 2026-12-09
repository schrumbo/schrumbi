use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::socks::{self, Target, reply};
use super::stack::dns_answer;
use super::*;
use crate::core::moodle::mock::{self, PASSWORD, Spec, USER};
use crate::core::moodle::{Client, Error, Site, login_with, scrub_all};

const PRIVATE: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
const PUBLIC: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";
const PRESHARED: &str = "FpCyhws9cxwWoV4xELtfJvjJN+zQVRPISllRWgeopVE=";

fn conf() -> String {
    format!(
        "\u{feff}# Zugang der Beispiel-Uni\r\n[Interface]\r\nPrivateKey = {PRIVATE}\r\nAddress = 10.8.0.5/24, fd00:8::5/64 ; zwei Adressen\r\nDNS = 10.8.0.1, fd00:8::1, uni.example\r\nMTU = 1380\r\n\r\n[Peer]\r\n# Server\r\nPublicKey = {PUBLIC}\r\nPresharedKey = {PRESHARED}\r\nEndpoint = [2001:db8::1]:51820\r\nAllowedIPs = 10.0.0.0/8, 141.0.0.0/16, ::/0\r\nPersistentKeepalive = 25\r\n"
    )
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("schrumbi-access-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn wireguard_files_are_read_leniently() {
    let wg = wireguard::parse(&conf()).unwrap();
    assert_eq!(wg.private_key, PRIVATE);
    assert_eq!(wg.addresses, vec![(IpAddr::from([10, 8, 0, 5]), 24), ("fd00:8::5".parse().unwrap(), 64)]);
    assert_eq!(wg.dns, vec![IpAddr::from([10, 8, 0, 1]), "fd00:8::1".parse().unwrap()]);
    assert_eq!((wg.mtu, wg.keepalive), (Some(1380), Some(25)));
    assert_eq!(wg.endpoint, "[2001:db8::1]:51820");
    assert_eq!(wg.preshared_key.as_deref(), Some(PRESHARED));
    assert_eq!(wg.allowed.len(), 3);
    let plain = format!("[Interface]\nPrivateKey={PRIVATE}\nAddress=10.1.2.3\n[Peer]\nPublicKey={PUBLIC}\nEndpoint=vpn.uni-beispiel.de:443\nPersistentKeepalive = off\n[Peer]\nPublicKey={PRIVATE}\nEndpoint=other:1\n");
    let wg = wireguard::parse(&plain).unwrap();
    assert_eq!((wg.addresses, wg.keepalive, wg.preshared_key, wg.endpoint.as_str(), wg.peer_key.as_str()), (vec![(IpAddr::from([10, 1, 2, 3]), 32)], None, None, "vpn.uni-beispiel.de:443", PUBLIC));
}

#[test]
fn broken_wireguard_files_get_one_plain_sentence() {
    let full = conf();
    for (text, words) in [
        ("hallo welt".to_string(), "keine WireGuard"),
        ("[Interface]\nPrivateKey = x\n".to_string(), "keine WireGuard"),
        (full.replace(&format!("PrivateKey = {PRIVATE}\r\n"), ""), "PrivateKey"),
        (full.replace("Endpoint = [2001:db8::1]:51820\r\n", ""), "Endpoint"),
        (full.replace("Address = 10.8.0.5/24, fd00:8::5/64 ; zwei Adressen\r\n", ""), "Address"),
        (full.replace(PUBLIC, "kaputt"), "beschädigt"),
        (full.replace(PRESHARED, "AAAA"), "beschädigt"),
        (full.replace("[2001:db8::1]:51820", "server-ohne-port"), "Serveradresse"),
        (full.replace("10.8.0.5/24", "10.8.0.5/40"), "Adresse"),
        (full.replace("MTU = 1380", "MTU = 12"), "MTU"),
        (full.replace("Address = 10.8.0.5/24", "Adresse ohne Gleich"), "keine WireGuard"),
    ] {
        let e = wireguard::parse(&text).unwrap_err();
        assert!(e.contains(words), "{e} / {words}");
        assert!(!e.contains(PRIVATE) && !e.contains(PRESHARED), "{e}");
    }
}

#[test]
fn any_handed_over_text_is_recognised() {
    assert!(matches!(detect(&conf(), Some("uni.conf")), Detected::Ready(Access::WireGuard { ref name, .. }) if name == "uni.conf"));
    let tcp = conf().replace("[Peer]", "[Peer]\nProxyEndpoint = https://vpn.example/proxyguard");
    assert_eq!(detect(&tcp, None), Detected::Unsupported(Unsupported::WireGuardTcp));
    #[cfg(unix)]
    {
        assert!(matches!(detect("client\ndev tun\nremote vpn.uni.de 1194\n<ca>\n</ca>", None), Detected::Ready(Access::OpenVpn { .. })));
        assert!(matches!(detect("irgendwas", Some("uni.ovpn")), Detected::Broken(ref m) if m.contains("fehlt die VPN-Adresse")));
    }
    #[cfg(not(unix))]
    {
        assert_eq!(detect("client\ndev tun\nremote vpn.uni.de 1194\n<ca>\n</ca>", None), Detected::Unsupported(Unsupported::OpenVpn));
        assert_eq!(detect("irgendwas", Some("uni.ovpn")), Detected::Unsupported(Unsupported::OpenVpn));
        assert!(Unsupported::OpenVpn.message().contains("Schalte es ein"));
    }
    assert!(matches!(detect("<?xml version=\"1.0\"?><AnyConnectProfile><ServerList><HostEntry><HostName>x</HostName></HostEntry></ServerList></AnyConnectProfile>", Some("p.xml")), Detected::Broken(ref m) if m.contains("fehlt die VPN-Adresse")));
    assert!(matches!(detect("vpn.uni-beispiel.de", None), Detected::Ready(Access::OpenConnect { .. })));
    assert_eq!(detect("<plist>IKEv2</plist>", Some("uni.mobileconfig")), Detected::Unsupported(Unsupported::Ipsec));
    let proxy = |t: &str| match detect(t, None) {
        Detected::Ready(Access::Proxy { proxy }) => proxy,
        other => panic!("{t}: {other:?}"),
    };
    assert_eq!(proxy("socks5://anna:g%40heim@proxy.uni.de:1080"), Proxy { kind: ProxyKind::Socks5, host: "proxy.uni.de".into(), port: 1080, user: "anna".into(), password: "g@heim".into() });
    assert_eq!(proxy("  http://proxy.uni.de:3128/ "), Proxy { kind: ProxyKind::Http, host: "proxy.uni.de".into(), port: 3128, user: String::new(), password: String::new() });
    assert_eq!(proxy("https://proxy.uni.de").port, 443);
    assert_eq!(proxy("proxy.uni.de:8080").kind, ProxyKind::Http);
    assert_eq!(proxy("10.0.0.1:1080").kind, ProxyKind::Socks5);
    assert_eq!(proxy("socks://[fd00::1]:1080").host, "fd00::1");
    for bad in ["http://proxy.uni.de:99999", "http://pro xy:1", "", "   "] {
        assert!(matches!(detect(bad, None), Detected::Broken(_)), "{bad}");
    }
    assert!(matches!(detect("Lieber Herr Mueller-C,\nanbei ...", None), Detected::Broken(_)));
    for moodle in ["https://moodle.uni-beispiel.de/course/view.php?id=5", "moodle.uni-beispiel.de", "https://elearning.uni-beispiel.de"] {
        assert!(matches!(detect(moodle, None), Detected::Broken(ref m) if m.contains("nicht die von Moodle")), "{moodle}");
    }
    assert!(matches!(detect("https://www.uni-beispiel.de/it/vpn", None), Detected::Broken(ref m) if m.contains("Webseite")));
    assert_eq!(proxy("lms-proxy.uni-beispiel.de:3128").host, "lms-proxy.uni-beispiel.de");
    assert_eq!(proxy("http://moodle-user:pw@proxy.uni-beispiel.de:3128").user, "moodle-user");
    let slash = proxy("socks5://anna:ge/heim?#@proxy.uni.de:1080");
    assert_eq!((slash.password.as_str(), slash.host.as_str(), slash.port), ("ge/heim?#", "proxy.uni.de", 1080));
    assert_eq!(ureq::Proxy::new(&slash.url()).unwrap().password(), Some("ge/heim?#"));
}

#[test]
fn reading_a_file_never_copies_it() {
    let dir = scratch("read");
    let path = dir.join("Beispiel.conf");
    std::fs::write(&path, conf()).unwrap();
    assert!(matches!(read_file(&path), Detected::Ready(_)));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::write(&path, vec![0xff, 0xfe, 0x00]).unwrap();
    assert!(matches!(read_file(&path), Detected::Broken(_)));
    std::fs::write(&path, vec![b'a'; 300 * 1024]).unwrap();
    assert!(matches!(read_file(&path), Detected::Broken(_)));
    assert!(matches!(read_file(&dir.join("fehlt.conf")), Detected::Broken(_)));
}

#[test]
fn secrets_never_show_in_prints_errors_or_the_wrong_files() {
    let Detected::Ready(access) = detect(&conf(), None) else { panic!() };
    let proxy = Access::Proxy { proxy: Proxy { kind: ProxyKind::Http, host: "p".into(), port: 1, user: "anna".into(), password: "streng-geheim".into() } };
    for printed in [format!("{access:?}"), format!("{proxy:?}"), access.summary(), proxy.summary()] {
        for secret in [PRIVATE, PRESHARED, "streng-geheim"] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }
    let mut secrets = access.secrets();
    secrets.extend(proxy.secrets());
    assert_eq!(secrets.len(), 3);
    let text = format!("failed: socks5h://anna:streng-geheim@p:1 key {PRIVATE} enc {}", url::form_urlencoded::byte_serialize(PRESHARED.as_bytes()).collect::<String>());
    let clean = scrub_all(&text, &secrets);
    for secret in [PRIVATE, PRESHARED, "streng-geheim"] {
        assert!(!clean.contains(secret), "{clean}");
    }
    assert!(!clean.contains("FpCyhws9cxwWoV4xELtfJvjJN%2BzQVRPISllRWgeopVE%3D"), "{clean}");
    let dir = scratch("store");
    let path = dir.join("moodle-access.json");
    save_at(&path, &access).unwrap();
    assert_eq!(load_from(&path), Some(access));
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    forget_at(&path).unwrap();
    assert!(!path.exists());
    forget_at(&path).unwrap();
}

#[test]
fn gateway_addresses_and_anyconnect_profiles_are_recognised() {
    let gateway = |t: &str| match detect(t, None) {
        Detected::Ready(Access::OpenConnect { gateway }) => gateway,
        other => panic!("{t}: {other:?}"),
    };
    let g = gateway("vpn.uni-beispiel.de");
    assert_eq!((g.server.as_str(), g.protocol, g.user.as_str(), g.pin.as_str()), ("https://vpn.uni-beispiel.de", Protocol::AnyConnect, "", ""));
    assert_eq!(gateway("  https://VPN.uni-beispiel.de:8443/Studierende ").server, "https://vpn.uni-beispiel.de:8443/Studierende");
    assert_eq!(gateway("https://vpn.uni-beispiel.de:443/").server, "https://vpn.uni-beispiel.de");
    assert_eq!(gateway("vpn.uni-beispiel.de:8443").server, "https://vpn.uni-beispiel.de:8443");
    assert_eq!(gateway("10.0.0.1").server, "https://10.0.0.1");
    assert_eq!(gateway("https://vpn").server, "https://vpn");
    assert_eq!(gateway("https://vpn.uni-beispiel.de/+CSCOE+/logon.html").protocol, Protocol::AnyConnect);
    assert_eq!(gateway("https://vpn.uni-beispiel.de/it/vpn").server, "https://vpn.uni-beispiel.de/it/vpn");
    let gp = gateway("https://gp.uni-beispiel.de/global-protect/login.esp?x=1#f");
    assert_eq!((gp.server.as_str(), gp.protocol), ("https://gp.uni-beispiel.de/global-protect/login.esp", Protocol::GlobalProtect));
    for (text, protocol) in [
        ("https://vpn.uni-beispiel.de/ssl-vpn/login.esp", Protocol::GlobalProtect),
        ("https://vpn.uni-beispiel.de/dana-na/auth/url_default/welcome.cgi", Protocol::Pulse),
        ("https://vpn.uni-beispiel.de/remote/login", Protocol::Fortinet),
        ("https://vpn.uni-beispiel.de/my.policy", Protocol::F5),
    ] {
        assert_eq!(gateway(text).protocol, protocol, "{text}");
    }
    for proxy in ["proxy.uni.de:8080", "cache.uni.de", "http://vpn.uni.de", "vpn.uni.de:3128", "vpn.uni.de:1080", "socks5://vpn.uni.de:1080", "wwwproxy.uni.de", "webproxy.uni.de:9999", "https://proxy.uni.de", "https://anna:pw@vpn.uni.de", "10.0.0.1:8888", "vpn.uni.de:8000", "vpn.uni.de:8118"] {
        assert!(matches!(detect(proxy, None), Detected::Ready(Access::Proxy { .. })), "{proxy}: {:?}", detect(proxy, None));
    }
    for broken in ["vpn.uni.de:abc", "https://vpn.uni.de:99999"] {
        assert!(matches!(detect(broken, None), Detected::Broken(_)), "{broken}");
    }
    assert!(matches!(detect("https://www.uni-beispiel.de/it/vpn", None), Detected::Broken(ref m) if m.contains("Webseite")));
    assert!(matches!(detect("https://moodle.uni-beispiel.de/", None), Detected::Broken(ref m) if m.contains("nicht die von Moodle")));
    let profile = |entry: &str| format!("\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<AnyConnectProfile xmlns=\"http://schemas.xmlsoap.org/encoding/\"><ServerList>{entry}</ServerList></AnyConnectProfile>");
    let found = |entry: &str| match detect(&profile(entry), Some("uni.xml")) {
        Detected::Ready(Access::OpenConnect { gateway }) => gateway,
        other => panic!("{entry}: {other:?}"),
    };
    let g = found("<HostEntry><HostName>Uni</HostName><HostAddress>vpn.uni-beispiel.de</HostAddress><UserGroup>Studierende</UserGroup></HostEntry><HostEntry><HostAddress>zweiter.uni.de</HostAddress></HostEntry>");
    assert_eq!((g.server.as_str(), g.protocol), ("https://vpn.uni-beispiel.de/Studierende", Protocol::AnyConnect));
    assert_eq!(found("<HostEntry><HostAddress>https://vpn.uni-beispiel.de:8443</HostAddress></HostEntry>").server, "https://vpn.uni-beispiel.de:8443");
    assert_eq!(found("<HostEntry><HostAddress>vpn.uni-beispiel.de</HostAddress><UserGroup>Alle Studierende</UserGroup></HostEntry>").server, "https://vpn.uni-beispiel.de/Alle%20Studierende");
    assert_eq!(found("<HostEntry><HostAddress> vpn.uni-beispiel.de </HostAddress><UserGroup></UserGroup></HostEntry>").server, "https://vpn.uni-beispiel.de");
    for bad in ["<HostEntry><HostName>x</HostName></HostEntry>", "<HostEntry><HostAddress>vpn uni</HostAddress></HostEntry>", ""] {
        assert!(matches!(detect(&profile(bad), Some("uni.xml")), Detected::Broken(_)), "{bad}");
    }
    assert!(matches!(detect("<HostEntry><HostAddress>vpn.uni.de</HostAddress></HostEntry>", None), Detected::Ready(Access::OpenConnect { .. })));
}

#[test]
fn an_openconnect_access_is_kept_private_and_old_files_still_load() {
    let gateway = Gateway { server: "https://vpn.uni-beispiel.de".into(), protocol: Protocol::GlobalProtect, user: "anna".into(), password: "streng-geheim".into(), group: String::new(), pin: String::new() };
    let access = Access::OpenConnect { gateway: gateway.clone() };
    for printed in [format!("{access:?}"), format!("{gateway:?}"), access.summary()] {
        assert!(!printed.contains("streng-geheim"), "{printed}");
    }
    assert_eq!(access.summary(), "GlobalProtect · vpn.uni-beispiel.de");
    assert_eq!(access.secrets(), vec!["streng-geheim".to_string()]);
    assert_eq!(Access::OpenConnect { gateway: Gateway { server: "https://[fd00::1]:8443/x".into(), ..gateway } }.outer_host(), "fd00::1");
    assert_eq!(Protocol::Juniper.cli(), "nc");
    assert_eq!(Protocol::Pulse.label(), "Ivanti Pulse Secure");
    assert!(system_wide_text().contains("VPN-Programm") && !system_wide_text().contains("%@"));
    let dir = scratch("openconnect-store");
    let path = dir.join("moodle-access.json");
    save_at(&path, &access).unwrap();
    assert_eq!(load_from(&path), Some(access));
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
    std::fs::write(&path, r#"{"kind":"proxy","proxy":{"kind":"http","host":"proxy.uni.de","port":3128}}"#).unwrap();
    assert!(matches!(load_from(&path), Some(Access::Proxy { .. })));
    std::fs::write(&path, r#"{"kind":"openconnect","gateway":{"server":"https://vpn.uni.de","protocol":"anyconnect"}}"#).unwrap();
    assert!(matches!(load_from(&path), Some(Access::OpenConnect { gateway }) if gateway.user.is_empty() && gateway.pin.is_empty()));
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

#[test]
fn socks5_handshake_with_password_and_every_refusal() {
    rt().block_on(async {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move {
            let t = socks::accept(&mut b, Some(("schrumbi", "pw"))).await;
            socks::send_reply(&mut b, reply::OK).await.unwrap();
            t
        });
        socks::connect(&mut a, &Target::Name("moodle.uni.de".into(), 443), Some(("schrumbi", "pw"))).await.unwrap();
        assert_eq!(server.await.unwrap().unwrap(), Target::Name("moodle.uni.de".into(), 443));

        let (mut a, mut b) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move { socks::accept(&mut b, Some(("schrumbi", "pw"))).await });
        let e = socks::connect(&mut a, &Target::Name("x".into(), 1), Some(("schrumbi", "falsch"))).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(server.await.unwrap().is_err());

        let (mut a, mut b) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move { socks::accept(&mut b, Some(("schrumbi", "pw"))).await });
        a.write_all(&[5, 1, 0]).await.unwrap();
        let mut got = [0u8; 2];
        a.read_exact(&mut got).await.unwrap();
        assert_eq!(got, [5, 0xff]);
        assert!(server.await.unwrap().is_err());

        let (mut a, mut b) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move { socks::accept(&mut b, None).await });
        a.write_all(&[5, 1, 0, 5, 2, 0, 1, 127, 0, 0, 1, 0, 80]).await.unwrap();
        let mut got = [0u8; 12];
        a.read_exact(&mut got).await.unwrap();
        assert_eq!(&got[..2], &[5, 0]);
        assert_eq!(&got[2..4], &[5, reply::COMMAND]);
        assert!(server.await.unwrap().is_err());

        let (mut a, mut b) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move { socks::accept(&mut b, None).await });
        a.write_all(&[5, 1, 0, 5, 1, 0, 9]).await.unwrap();
        let mut got = [0u8; 6];
        a.read_exact(&mut got).await.unwrap();
        assert_eq!(&got[2..4], &[5, reply::ADDRESS]);
        assert!(server.await.unwrap().is_err());

        let (mut a, mut b) = tokio::io::duplex(1024);
        let v6: std::net::SocketAddr = "[fd00::1]:8443".parse().unwrap();
        let server = tokio::spawn(async move {
            let t = socks::accept(&mut b, None).await;
            socks::send_reply(&mut b, reply::HOST).await.unwrap();
            t
        });
        let e = socks::connect(&mut a, &Target::Ip(v6), None).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::HostUnreachable);
        assert_eq!(server.await.unwrap().unwrap(), Target::Ip(v6));
    });
}

#[test]
fn the_mock_name_server_answers_only_its_names() {
    let names = HashMap::from([("moodle.uni-netz.test".to_string(), Ipv4Addr::new(10, 77, 0, 1))]);
    let query = |name: &str, kind: u16| {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.extend_from_slice(&[0, (kind >> 8) as u8, kind as u8, 0, 1]);
        q
    };
    let a = dns_answer(&query("Moodle.Uni-Netz.test", 1), &names).unwrap();
    assert_eq!((&a[..2], a[3] & 0x0f, a[7]), (&[0x12, 0x34][..], 0, 1));
    assert_eq!(&a[a.len() - 4..], &[10, 77, 0, 1]);
    let none = dns_answer(&query("google.com", 1), &names).unwrap();
    assert_eq!((none[3] & 0x0f, none[7]), (3, 0));
    let v6 = dns_answer(&query("moodle.uni-netz.test", 28), &names).unwrap();
    assert_eq!((v6[3] & 0x0f, v6[7]), (0, 0));
    assert!(dns_answer(&[1, 2, 3], &names).is_none());
}

fn vpn_mock(big: u64) -> (mock::Server, Site) {
    let server = mock::start(Spec { vpn_only: true, courses: 2, files: 6, big, ..Spec::default() }).unwrap();
    let site = Site::parse(&server.address).unwrap();
    (server, site)
}

fn wireguard_of(server: &mock::Server) -> Access {
    match detect(&server.network.as_ref().unwrap().wireguard, Some("uni-netz.conf")) {
        Detected::Ready(a) => a,
        other => panic!("{other:?}"),
    }
}

#[test]
fn moodle_inside_the_university_network_is_unreachable_without_access() {
    let (server, site) = vpn_mock(0);
    assert_eq!(site.host(), mock::INTERNAL_HOST);
    assert_eq!(login_with(&site, USER, PASSWORD, None), Err(Error::Offline));
    let direct = Site::parse(&server.direct).unwrap();
    assert_eq!(login_with(&direct, USER, PASSWORD, None), Err(Error::NotMoodle));
}

#[test]
fn login_courses_and_download_through_a_wireguard_tunnel() {
    let (server, site) = vpn_mock(0);
    let relay = relay::Relay::open(None).unwrap();
    let route = route_for(&wireguard_of(&server), Some(&relay)).unwrap();
    let token = login_with(&site, USER, PASSWORD, Some(&route)).unwrap();
    assert_eq!(token, mock::TOKEN);
    assert!(relay.running());
    let client = Client::with_route(site.clone(), token, Some(route));
    let listing = client.listing(&AtomicBool::new(false)).unwrap();
    assert_eq!((listing.courses.len(), listing.files.len(), listing.missed.len()), (2, 6, 0));
    let dir = scratch("tunnel");
    for file in &listing.files {
        let path = client.download(file, &dir, &file.name, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), file.size);
    }
    let health = relay.health.lock().unwrap().clone();
    assert!(health.handshake.is_some() && health.problem.is_none() && health.bytes > 0);
    let wrong_password = login_with(&site, USER, "falsch", client_route(&relay, &server).as_ref());
    assert_eq!(wrong_password, Err(Error::WrongLogin));
    assert!(test(&wireguard_of(&server), &server.address, Some(&relay)).is_ok());
}

#[test]
fn a_wireguard_file_without_a_name_server_asks_this_computer() {
    let (server, site) = vpn_mock(0);
    stack::know_in_tests(mock::INTERNAL_HOST, mock::INTERNAL_IP.into());
    let text = server.network.as_ref().unwrap().wireguard.lines().filter(|l| !l.starts_with("DNS")).collect::<Vec<_>>().join("\n");
    let Detected::Ready(access) = detect(&text, Some("uni-netz.conf")) else { panic!("not recognised") };
    let relay = relay::Relay::open(None).unwrap();
    let route = route_for(&access, Some(&relay)).unwrap();
    assert_eq!(login_with(&site, USER, PASSWORD, Some(&route)), Ok(mock::TOKEN.to_string()));
}

fn client_route(relay: &relay::Relay, server: &mock::Server) -> Option<Route> {
    route_for(&wireguard_of(server), Some(relay))
}

#[test]
fn both_proxy_kinds_reach_the_moodle_and_wrong_passwords_say_so() {
    let (server, site) = vpn_mock(0);
    let network = server.network.clone().unwrap();
    for url in [&network.socks, &network.http] {
        let Detected::Ready(access) = detect(url, None) else { panic!("{url}") };
        let route = route_for(&access, None).unwrap();
        assert_eq!(login_with(&site, USER, PASSWORD, Some(&route)).unwrap(), mock::TOKEN, "{url}");
        let client = Client::with_route(site.clone(), mock::TOKEN.into(), Some(route));
        assert_eq!(client.site_info().unwrap().user, 42);
        assert!(test(&access, &server.address, None).is_ok());
        let Detected::Ready(wrong) = detect(&url.replace(":geheim@", ":falsch@"), None) else { panic!() };
        let route = route_for(&wrong, None).unwrap();
        let e = login_with(&site, USER, PASSWORD, Some(&route)).unwrap_err();
        assert!(matches!(e, Error::Access(ref m) if m.contains("Proxy")), "{url}: {e:?}");
        assert!(!e.message().contains("falsch"));
        assert!(test(&wrong, &server.address, None).is_err());
    }
}

#[test]
fn a_rejected_key_ends_in_a_calm_sentence_and_the_network_stops_when_quiet() {
    let (server, site) = vpn_mock(0);
    let Access::WireGuard { mut config, name } = wireguard_of(&server) else { panic!() };
    config.private_key = PRIVATE.into();
    let relay = relay::Relay::open(Some(Duration::from_millis(400))).unwrap();
    let route = route_for(&Access::WireGuard { config, name }, Some(&relay)).unwrap();
    let started = Instant::now();
    let e = login_with(&site, USER, PASSWORD, Some(&route)).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    assert!(matches!(e, Error::Access(_)), "{e:?}");
    assert_eq!(relay.health.lock().unwrap().problem, Some(stack::Problem::NoHandshake));
    wait_until(|| !relay.running());
    let route = route_for(&wireguard_of(&server), Some(&relay)).unwrap();
    assert!(login_with(&site, USER, PASSWORD, Some(&route)).is_ok());
    assert!(relay.running());
    wait_until(|| !relay.running());
    assert!(login_with(&site, USER, PASSWORD, Some(&route)).is_ok());
}

fn wait_until(done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_large_file_streams_through_the_tunnel_and_cancels() {
    let (server, site) = vpn_mock(24 << 20);
    let relay = relay::Relay::open(None).unwrap();
    let client = Client::with_route(site, mock::TOKEN.into(), client_route(&relay, &server));
    let listing = client.listing(&AtomicBool::new(false)).unwrap();
    let big = listing.files.iter().find(|f| f.size == 24 << 20).unwrap();
    let dir = scratch("big");
    let mut steps = 0;
    let started = Instant::now();
    let path = client.download(big, &dir, &big.name, &AtomicBool::new(false), |_| steps += 1).unwrap();
    let took = started.elapsed();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 24 << 20);
    assert!(steps > 10);
    eprintln!("24 MiB through the tunnel in {took:?}: {:.1} MB/s", 24.0 * 1.048_576 / took.as_secs_f64());
    let cancel = AtomicBool::new(false);
    let mut seen = 0u64;
    let e = client.download(big, &dir, "zwei.mp4", &cancel, |n| {
        seen = n;
        if n > 1 << 20 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert_eq!(e, Err(Error::Cancelled));
    assert!(seen < 24 << 20);
    assert!(!dir.join("zwei.mp4").exists());
}

#[cfg(unix)]
mod packets {
    use std::net::SocketAddr;
    use std::os::unix::net::{UnixDatagram, UnixStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    use super::super::bridge::{Door, Guard, Hello, raise_buffers, run, send_hello};
    use super::super::relay::{Start, Tunnel};
    use super::super::stack::{Problem, Stack};
    use super::*;

    fn vars(more: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = [("INTERNAL_IP4_ADDRESS", "10.0.0.7"), ("ifconfig_local", "10.8.0.2"), ("VPNPID", "4242"), ("PATH", "/usr/bin"), ("SECRET_TOKEN", "geheim"), ("HOME", "/home/beispiel")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        v.extend(more.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        v
    }

    fn env_of(door: &Door, name: &str) -> String {
        door.env().into_iter().find(|(k, _)| k == name).map(|(_, v)| v).unwrap()
    }

    async fn frame(stream: &mut tokio::net::UnixStream, packet: &[u8]) {
        let mut head = (packet.len() as u16).to_be_bytes().to_vec();
        head.extend_from_slice(packet);
        stream.write_all(&head).await.unwrap();
    }

    async fn unframe(stream: &mut tokio::net::UnixStream) -> Vec<u8> {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        let mut body = vec![0u8; u16::from_be_bytes(head) as usize];
        stream.read_exact(&mut body).await.unwrap();
        body
    }

    fn packet(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[test]
    fn bridge_hello_and_packets_both_ways() {
        let door = Door::open().unwrap();
        let path = env_of(&door, "SCHRUMBI_BRIDGE_SOCKET");
        let token = env_of(&door, "SCHRUMBI_BRIDGE_TOKEN");
        assert!(path.len() < 100 && std::path::Path::new(&path).exists());
        assert!(!env_of(&door, "SCHRUMBI_BRIDGE_EXE").is_empty());
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(std::path::Path::new(&path).parent().unwrap()).unwrap().permissions()) & 0o777, 0o700);
        let (program, fd) = UnixDatagram::pair().unwrap();
        raise_buffers(&program);
        raise_buffers(&fd);
        program.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let wrong = UnixStream::connect(&path).unwrap();
        send_hello(&wrong, "falsch", vars(&[])).unwrap();
        let ours = UnixStream::connect(&path).unwrap();
        send_hello(&ours, &token, vars(&[])).unwrap();
        let bridge = std::thread::spawn(move || run(fd, ours, Guard::None));
        rt().block_on(async {
            let (mut stream, hello) = door.accept(Duration::from_secs(10)).await.unwrap();
            let mut keys: Vec<&str> = hello.env.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["INTERNAL_IP4_ADDRESS", "VPNPID", "ifconfig_local"]);
            assert_eq!(hello.env["INTERNAL_IP4_ADDRESS"], "10.0.0.7");
            for (i, size) in [1usize, 1400, 65_000].into_iter().enumerate() {
                let up = packet(size, i as u8);
                program.send(&up).unwrap();
                assert_eq!(unframe(&mut stream).await, up, "datagram to frame, {size}");
                let down = packet(size, 100 + i as u8);
                frame(&mut stream, &down).await;
                let mut got = vec![0u8; 65_535];
                let n = program.recv(&mut got).unwrap();
                assert_eq!(&got[..n], &down[..], "frame to datagram, {size}");
            }
            let late = UnixStream::connect(&path).unwrap();
            send_hello(&late, "falsch", vars(&[])).unwrap();
            assert_eq!(door.accept(Duration::from_millis(300)).await.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
            drop(stream);
        });
        assert_eq!(bridge.join().unwrap(), 0);
        let dir = std::path::Path::new(&path).parent().unwrap().to_path_buf();
        drop(door);
        assert!(!dir.exists());
    }

    #[test]
    fn the_bridge_stops_when_the_program_side_is_gone() {
        let (program, fd) = UnixDatagram::pair().unwrap();
        let (ours, theirs) = UnixStream::pair().unwrap();
        let bridge = std::thread::spawn(move || run(fd, ours, Guard::None));
        drop(program);
        let until = Instant::now() + Duration::from_secs(10);
        while !bridge.is_finished() {
            assert!(Instant::now() < until, "bridge did not stop");
            let _ = std::io::Write::write_all(&mut &theirs, &[0, 4, 1, 2, 3, 4]);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(bridge.join().unwrap(), 0);
    }

    #[test]
    fn hello_variables_become_a_link() {
        let hello = |pairs: &[(&str, &str)]| Hello { env: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        let v4 = |a: [u8; 4]| IpAddr::from(a);
        let (addresses, dns, mtu) = hello(&[("INTERNAL_IP4_ADDRESS", "10.1.2.3"), ("INTERNAL_IP4_NETMASKLEN", "24"), ("INTERNAL_IP6_ADDRESS", "fd00::5/64"), ("INTERNAL_IP4_DNS", "10.1.0.1 10.1.0.2"), ("INTERNAL_IP6_DNS", "fd00::1"), ("INTERNAL_IP4_MTU", "1300")]).link().unwrap();
        assert_eq!(addresses, vec![(v4([10, 1, 2, 3]), 24), ("fd00::5".parse().unwrap(), 64)]);
        assert_eq!(dns, vec![v4([10, 1, 0, 1]), v4([10, 1, 0, 2]), "fd00::1".parse().unwrap()]);
        assert_eq!(mtu, 1300);
        let (addresses, dns, mtu) = hello(&[("INTERNAL_IP4_ADDRESS", "10.1.2.3"), ("INTERNAL_IP4_NETMASK", "255.255.0.0"), ("INTERNAL_IP6_ADDRESS", "fd00::5")]).link().unwrap();
        assert_eq!(addresses, vec![(v4([10, 1, 2, 3]), 16), ("fd00::5".parse().unwrap(), 128)]);
        assert_eq!((dns.len(), mtu), (0, 1400));
        assert_eq!(hello(&[("INTERNAL_IP4_ADDRESS", "10.1.2.3")]).link().unwrap().0, vec![(v4([10, 1, 2, 3]), 32)]);
        let (addresses, dns, mtu) = hello(&[("ifconfig_local", "10.8.0.6"), ("ifconfig_netmask", "255.255.255.0"), ("ifconfig_ipv6_local", "fd00:8::6"), ("ifconfig_ipv6_netbits", "112"), ("TUNTAP_MTU", "1500"), ("foreign_option_2", "dhcp-option DNS 10.8.0.2"), ("foreign_option_1", "dhcp-option DNS 10.8.0.1"), ("foreign_option_3", "dhcp-option DOMAIN uni.example")]).link().unwrap();
        assert_eq!(addresses, vec![(v4([10, 8, 0, 6]), 24), ("fd00:8::6".parse().unwrap(), 112)]);
        assert_eq!(dns, vec![v4([10, 8, 0, 1]), v4([10, 8, 0, 2])]);
        assert_eq!(mtu, 1500);
        assert_eq!(hello(&[("INTERNAL_IP4_ADDRESS", "kaputt"), ("INTERNAL_IP4_DNS", "10.0.0.1")]).link(), None);
        assert_eq!(hello(&[]).link(), None);
    }

    fn tunnel(moodle: SocketAddr, starts: Arc<AtomicUsize>, cuts: Arc<Mutex<Vec<UnixStream>>>) -> Start {
        Arc::new(move |shared| {
            let (starts, cuts) = (starts.clone(), cuts.clone());
            Box::pin(async move {
                starts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (client_end, bridge_client) = UnixStream::pair()?;
                let (bridge_server, server_end) = UnixStream::pair()?;
                let (a, b) = UnixDatagram::pair()?;
                cuts.lock().unwrap().push(bridge_client.try_clone()?);
                std::thread::spawn(move || run(a, bridge_client, Guard::None));
                std::thread::spawn(move || run(b, bridge_server, Guard::None));
                client_end.set_nonblocking(true)?;
                server_end.set_nonblocking(true)?;
                let server = Stack::serve_packets(tokio::net::UnixStream::from_std(server_end)?, (Ipv4Addr::new(10, 77, 0, 1).into(), 24), mock::network_serve(moodle));
                let (keep, cmds) = tokio::sync::mpsc::unbounded_channel();
                tokio::spawn(async move {
                    server.run(cmds, None).await;
                    drop(keep);
                });
                Ok(Stack::packets(tokio::net::UnixStream::from_std(client_end)?, &[(Ipv4Addr::new(10, 77, 0, 2).into(), 32)], &[Ipv4Addr::new(10, 77, 0, 1).into()], 1400, shared))
            })
        })
    }

    type Rig = (mock::Server, Site, relay::Relay, Route, Arc<AtomicUsize>, Arc<Mutex<Vec<UnixStream>>>);

    fn setup(big: u64) -> Rig {
        let (server, site) = vpn_mock(big);
        let moodle: SocketAddr = server.direct.trim_start_matches("http://").parse().unwrap();
        let (starts, cuts) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
        let relay = relay::Relay::open(None).unwrap();
        relay.set_tunnel(Some(Tunnel::Start(tunnel(moodle, starts.clone(), cuts.clone()))));
        let route = Route { proxy: ureq::Proxy::new(&relay.proxy_url()).unwrap(), outer: "127.0.0.1".into(), health: Some(relay.health.clone()), program: "" };
        (server, site, relay, route, starts, cuts)
    }

    #[test]
    fn login_and_download_through_a_packet_tunnel() {
        let (_server, site, relay, route, starts, _) = setup(24 << 20);
        let token = login_with(&site, USER, PASSWORD, Some(&route)).unwrap();
        assert_eq!(token, mock::TOKEN);
        assert!(relay.running());
        let client = Client::with_route(site.clone(), token, Some(route.clone()));
        let listing = client.listing(&AtomicBool::new(false)).unwrap();
        assert_eq!((listing.courses.len(), listing.files.len()), (2, 7));
        let dir = scratch("packets");
        for file in &listing.files {
            let started = Instant::now();
            let path = client.download(file, &dir, &file.name, &AtomicBool::new(false), |_| {}).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), file.size);
            if file.size == 24 << 20 {
                eprintln!("24 MiB through the packet tunnel in {:?}", started.elapsed());
            }
        }
        assert_eq!(login_with(&site, USER, "falsch", Some(&route)), Err(Error::WrongLogin));
        let health = relay.health.lock().unwrap().clone();
        assert!(health.handshake.is_some() && health.problem.is_none() && health.bytes > 0);
        assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn the_packet_tunnel_reports_a_dropped_link() {
        let (_server, site, relay, route, starts, cuts) = setup(0);
        assert!(login_with(&site, USER, PASSWORD, Some(&route)).is_ok());
        cuts.lock().unwrap()[0].shutdown(std::net::Shutdown::Both).unwrap();
        wait_until(|| relay.health.lock().unwrap().problem == Some(Problem::LinkGone));
        assert!(trouble(&route).contains("abgebrochen"));
        wait_until(|| !relay.running());
        assert!(login_with(&site, USER, PASSWORD, Some(&route)).is_ok());
        assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert!(relay.health.lock().unwrap().problem.is_none());
    }
}

#[test]
fn helper_entry() {
    let Ok(role) = std::env::var("SCHRUMBI_TEST_ROLE") else { return };
    #[cfg(unix)]
    {
        let code = match role.as_str() {
            "openconnect" => {
                let args = match std::env::var("SCHRUMBI_TEST_ARGS") {
                    Ok(joined) => joined.lines().map(str::to_string).collect(),
                    Err(_) => std::env::args().skip_while(|a| a != "--").skip(1).collect(),
                };
                mock::fake_openconnect(args)
            }
            "openvpn" => {
                let args = match std::env::var("SCHRUMBI_TEST_ARGS") {
                    Ok(joined) => joined.lines().map(str::to_string).collect(),
                    Err(_) => std::env::args().skip_while(|a| a != "--").skip(1).collect(),
                };
                mock::fake_openvpn(args)
            }
            "bridge" => bridge::entry().unwrap_or(1),
            _ => return,
        };
        std::process::exit(code);
    }
    #[cfg(not(unix))]
    let _ = role;
}

#[cfg(unix)]
mod openconnect_flow {
    use std::net::SocketAddr;
    use std::sync::OnceLock;

    use super::super::bridge::Door;
    use super::super::external::{self, Found};
    use super::super::openconnect::{self, Ask, Env, Fail, Step, parse_cookie};
    use super::super::stack::Problem;
    use super::*;
    use crate::core::moodle::mock::{FakeGateway, Launch, fake_gateway};

    pub(super) fn helper_args() -> Vec<String> {
        let parent = module_path!().rsplit_once("::").map_or("", |(parent, _)| parent);
        let path = parent.split_once("::").map_or("", |(_, rest)| rest);
        ["--exact".to_string(), format!("{path}::helper_entry"), "--nocapture".to_string(), "--quiet".to_string()].into()
    }

    pub(super) fn bridge_wrapper() -> std::path::PathBuf {
        static WRAPPER: OnceLock<std::path::PathBuf> = OnceLock::new();
        WRAPPER
            .get_or_init(|| {
                let path = scratch("bridge-wrapper").join("bridge");
                let args = helper_args().iter().map(|a| format!("'{a}'")).collect::<Vec<_>>().join(" ");
                std::fs::write(&path, format!("#!/bin/sh\nexport SCHRUMBI_TEST_ROLE=bridge\nexec '{}' {args} >/dev/null\n", std::env::current_exe().unwrap().display())).unwrap();
                std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
                path
            })
            .clone()
    }

    struct Rig {
        #[allow(dead_code)]
        server: mock::Server,
        site: Site,
        fake: FakeGateway,
        gateway: Gateway,
        relay: relay::Relay,
    }

    impl Rig {
        fn new(name: &str, scenario: &str, idle: Option<Duration>, big: u64) -> Rig {
            let (server, site) = vpn_mock(big);
            let moodle: SocketAddr = server.direct.trim_start_matches("http://").parse().unwrap();
            let launch = Launch { exe: std::env::current_exe().unwrap(), args: helper_args(), libtest: true, scenario: Some(scenario.to_string()) };
            let fake = fake_gateway(moodle, launch).unwrap();
            let gateway = Gateway { server: format!("https://{}/{name}", mock::GATEWAY_HOST), protocol: Protocol::AnyConnect, user: "student".into(), password: "geheim".into(), group: String::new(), pin: String::new() };
            openconnect::use_in_tests(&gateway.server, Env { program: Some(fake.bin.join("openconnect")), bridge_exe: Some(bridge_wrapper()) });
            Rig { server, site, fake, gateway, relay: relay::Relay::open(idle).unwrap() }
        }

        fn access(&self) -> Access {
            Access::OpenConnect { gateway: self.gateway.clone() }
        }

        fn route(&self) -> Route {
            route_for(&self.access(), Some(&self.relay)).unwrap()
        }

        fn program(&self) -> std::path::PathBuf {
            self.fake.bin.join("openconnect")
        }

        fn runs(&self, phase: u8) -> usize {
            self.fake.lines().iter().filter(|l| l.starts_with(&format!("run phase={phase} "))).count()
        }

        fn signals(&self) -> Vec<String> {
            self.fake.lines().iter().filter_map(|l| l.strip_prefix("signal ")).map(|l| l.rsplit(' ').next().unwrap_or_default().to_string()).collect()
        }

        fn pid(&self, phase: u8) -> i32 {
            let line = self.fake.lines().into_iter().rev().find(|l| l.starts_with(&format!("run phase={phase} "))).unwrap();
            line.split_whitespace().find_map(|w| w.strip_prefix("pid=")).unwrap().parse().unwrap()
        }

        fn login(&self) -> Result<String, Error> {
            login_with(&self.site, USER, PASSWORD, Some(&self.route()))
        }

        fn finish(&self) {
            self.relay.set_tunnel(None);
        }
    }

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn drive(login: &mut openconnect::Login) -> Step {
        login.next(Duration::from_secs(20))
    }

    #[test]
    fn openconnect_version_and_protocols_are_read() {
        let rig = Rig::new("version", "plain", None, 0);
        match external::probe(&rig.program()) {
            Found::Ready { path, version, protocols } => {
                assert_eq!((path, version), (rig.program(), (9, 12)));
                assert_eq!(protocols, ["anyconnect", "nc", "gp", "pulse", "f5", "fortinet", "array"]);
            }
            other => panic!("{other:?}"),
        }
        let old = scratch("old").join("openconnect");
        std::fs::write(&old, "#!/bin/sh\necho 'OpenConnect version v8.20'\n").unwrap();
        std::fs::set_permissions(&old, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(matches!(external::probe(&old), Found::TooOld { version: (8, 20), .. }));
        std::fs::write(&old, "#!/bin/sh\necho 'OpenConnect version v9.12-3-gabc1234'\nsleep 0\n").unwrap();
        assert!(matches!(external::probe(&old), Found::Ready { version: (9, 12), ref protocols, .. } if protocols.is_empty()));
        std::fs::write(&old, "#!/bin/sh\necho 'something else'\n").unwrap();
        assert!(matches!(external::probe(&old), Found::Missing { .. }));
        assert!(matches!(external::probe(&old.with_file_name("fehlt")), Found::Missing { .. }));
        let brew = scratch("brew").join("brew");
        std::fs::write(&brew, "#!/bin/sh\necho 'Error: kaputt'\nexit 1\n").unwrap();
        std::fs::set_permissions(&brew, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(external::install_openconnect(&brew).unwrap_err().to_string(), "Error: kaputt");
        std::fs::write(&brew, "#!/bin/sh\n[ \"$*\" = \"install openconnect\" ] && [ \"$HOMEBREW_NO_AUTO_UPDATE\" = 1 ]\n").unwrap();
        external::install_openconnect(&brew).unwrap();
        assert!(external::install_openconnect(&brew.with_file_name("fehlt")).is_err());
        assert!(external::OPENCONNECT_GUIDE_MAC.starts_with("https://") && external::OPENCONNECT_GUIDE_LINUX.starts_with("https://"));
        assert!(Unsupported::AnyConnect.name().contains("AnyConnect"));
        let started = Instant::now();
        std::fs::write(&old, "#!/bin/sh\nexec sleep 30\n").unwrap();
        assert!(matches!(external::probe(&old), Found::Missing { .. }));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn programs_are_upgraded_with_brew() {
        let brew = scratch("brew-upgrade").join("brew");
        let script = |body: &str| {
            std::fs::write(&brew, body).unwrap();
            std::fs::set_permissions(&brew, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        };
        script("#!/bin/sh\necho 'Error: kaputt'\nexit 1\n");
        assert_eq!(external::upgrade_openconnect(&brew).unwrap_err().to_string(), "Error: kaputt");
        assert_eq!(external::upgrade_openvpn(&brew).unwrap_err().to_string(), "Error: kaputt");
        script("#!/bin/sh\n[ \"$*\" = \"upgrade openconnect\" ] && [ \"$HOMEBREW_NO_AUTO_UPDATE\" = 1 ]\n");
        external::upgrade_openconnect(&brew).unwrap();
        assert!(external::upgrade_openvpn(&brew).is_err());
        script("#!/bin/sh\n[ \"$*\" = \"upgrade openvpn\" ] && [ \"$HOMEBREW_NO_AUTO_UPDATE\" = 1 ]\n");
        external::upgrade_openvpn(&brew).unwrap();
        assert!(external::upgrade_openvpn(&brew.with_file_name("fehlt")).is_err());
    }

    #[test]
    fn failures_have_one_plain_sentence() {
        assert!(fail_text(&Fail::WrongPassword).contains("Benutzername oder Passwort"));
        assert!(fail_text(&Fail::VendorOnly).contains("VPN-Programm"));
        assert!(fail_text(&Fail::NoGateway).contains("antwortet gerade nicht"));
        assert_eq!(fail_text(&Fail::Other("Etwas ging schief".into())), "Etwas ging schief");
        assert!(!fail_text(&Fail::Other(String::new())).is_empty());
        assert!(pending_of(&Access::Proxy { proxy: Proxy { kind: ProxyKind::Http, host: "p".into(), port: 1, user: String::new(), password: String::new() } }).is_none());
    }

    #[test]
    fn cookie_lines_are_unquoted_like_a_shell() {
        let cookie = parse_cookie("COOKIE='abc'\\''def'\nHOST='h'\nCONNECT_URL='https://vpn.uni.de/'\nFINGERPRINT='pin-sha256:X='\nRESOLVE='a:1.2.3.4'\nOTHER='x'\n").unwrap();
        assert_eq!((cookie.cookie.as_str(), cookie.host.as_str(), cookie.connect_url.as_str(), cookie.fingerprint.as_str(), cookie.resolve.as_str()), ("abc'def", "h", "https://vpn.uni.de/", "pin-sha256:X=", "a:1.2.3.4"));
        assert!(!format!("{cookie:?}").contains("abc"));
        assert!(parse_cookie("HOST='h'\n").is_none());
        assert!(parse_cookie("COOKIE=''\nCONNECT_URL='x'\n").is_none());
    }

    #[test]
    fn login_through_openconnect_and_download() {
        let rig = Rig::new("download", "plain", None, 24 << 20);
        let route = rig.route();
        let token = login_with(&rig.site, USER, PASSWORD, Some(&route)).unwrap();
        assert_eq!(token, mock::TOKEN);
        assert!(rig.relay.running());
        let client = Client::with_route(rig.site.clone(), token, Some(route.clone()));
        let listing = client.listing(&AtomicBool::new(false)).unwrap();
        assert_eq!((listing.courses.len(), listing.files.len()), (2, 7));
        let dir = scratch("openconnect-download");
        for file in &listing.files {
            let started = Instant::now();
            let path = client.download(file, &dir, &file.name, &AtomicBool::new(false), |_| {}).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), file.size);
            if file.size == 24 << 20 {
                eprintln!("24 MiB through OpenConnect in {:?}", started.elapsed());
            }
        }
        assert_eq!(login_with(&rig.site, USER, "falsch", Some(&route)), Err(Error::WrongLogin));
        let health = rig.relay.health.lock().unwrap().clone();
        assert!(health.handshake.is_some() && health.problem.is_none() && health.bytes > 0);
        assert_eq!((rig.runs(1), rig.runs(2)), (1, 1));
        assert!(test(&rig.access(), &rig.server.address, Some(&rig.relay)).is_ok());
        assert_eq!(rig.runs(2), 1);
        rig.finish();
    }

    #[test]
    fn group_and_code_are_asked_and_answered() {
        let rig = Rig::new("ask", "group,code", None, 0);
        assert!(rig.login().is_err());
        assert!(matches!(openconnect::pending(&rig.gateway), Some(Ask::Group { .. } | Ask::Code { .. })));
        assert!(trouble(&rig.route()).contains("Code"));
        assert!(rig.login().is_err());
        assert_eq!((rig.runs(1), rig.runs(2)), (1, 0));
        let mut login = openconnect::login(&rig.gateway).unwrap();
        let Step::Ask(Ask::Group { label, choices }) = drive(&mut login) else { panic!("no group") };
        assert_eq!((label.as_str(), choices.as_slice()), ("GROUP:", ["Studierende".to_string(), "Mitarbeitende".to_string()].as_slice()));
        login.answer("Studierende");
        let Step::Ask(Ask::Code { label }) = drive(&mut login) else { panic!("no code") };
        assert_eq!(label, "Response");
        login.answer("123456");
        let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
        assert!(cookie.cookie.starts_with("fakecookie-") && cookie.needed_code);
        assert_eq!((cookie.host.as_str(), cookie.connect_url.as_str(), cookie.fingerprint.as_str()), ("127.0.0.1", "https://vpn.uni-netz.test/", "pin-sha256:FAKEPIN="));
        drop(login);
        openconnect::remember(&rig.gateway, cookie);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        assert_eq!((rig.runs(1), rig.runs(2)), (2, 1));
        let mut wrong = openconnect::login(&rig.gateway).unwrap();
        assert!(matches!(drive(&mut wrong), Step::Ask(_)));
        wrong.answer("Studierende");
        assert!(matches!(drive(&mut wrong), Step::Ask(Ask::Code { .. })));
        wrong.answer("000000");
        assert!(matches!(drive(&mut wrong), Step::Failed(Fail::WrongPassword)));
        rig.finish();
    }

    #[test]
    fn a_wrong_password_is_tried_exactly_once() {
        let rig = Rig::new("wrongpw", "wrongpw", None, 0);
        let started = Instant::now();
        assert!(rig.login().is_err());
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::WrongPassword));
        assert!(trouble(&rig.route()).contains("Passwort"));
        wait_until(|| !rig.relay.running());
        assert!(rig.login().is_err());
        assert!(rig.login().is_err());
        assert_eq!(rig.runs(1), 1);
        assert_eq!(rig.runs(2), 0);
        openconnect::saved(&rig.gateway);
        assert!(rig.login().is_err());
        assert_eq!(rig.runs(1), 2);
        rig.finish();
    }

    #[test]
    fn an_unknown_certificate_asks_and_pins() {
        let rig = Rig::new("cert", "cert", None, 0);
        let mut login = openconnect::login(&rig.gateway).unwrap();
        assert_eq!(drive(&mut login), Step::Ask(Ask::Trust { pin: "pin-sha256:FAKEPIN=".into(), changed: false }));
        drop(login);
        assert!(rig.login().is_err());
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::NeedsTrust));
        assert!(trouble(&rig.route()).contains("Bestätigung"));
        let pinned = Gateway { pin: "pin-sha256:FAKEPIN=".into(), ..rig.gateway.clone() };
        let mut login = openconnect::login(&pinned).unwrap();
        let Step::Done(cookie) = drive(&mut login) else { panic!("not done") };
        assert!(!cookie.needed_code);
        drop(login);
        let line = rig.fake.lines().into_iter().rfind(|l| l.starts_with("run phase=1 ")).unwrap();
        assert!(line.contains("--servercert pin-sha256:FAKEPIN="), "{line}");
        rig.finish();
    }

    #[test]
    fn hostscan_needs_the_universitys_own_program() {
        let rig = Rig::new("hostscan", "hostscan", None, 0);
        let mut login = openconnect::login(&rig.gateway).unwrap();
        assert_eq!(drive(&mut login), Step::Failed(Fail::VendorOnly));
        drop(login);
        assert!(rig.login().is_err());
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::VendorOnly));
        assert!(trouble(&rig.route()).contains("VPN-Programm"));
        rig.finish();
    }

    #[test]
    fn a_missing_program_is_one_calm_sentence() {
        let rig = Rig::new("missing", "plain", None, 0);
        let gateway = Gateway { server: format!("https://{}/nobody", mock::GATEWAY_HOST), ..rig.gateway.clone() };
        openconnect::use_in_tests(&gateway.server, Env { program: Some(scratch("none").join("openconnect")), bridge_exe: None });
        let access = Access::OpenConnect { gateway: gateway.clone() };
        let route = route_for(&access, Some(&rig.relay)).unwrap();
        assert!(login_with(&rig.site, USER, PASSWORD, Some(&route)).is_err());
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::ProgramMissing));
        assert!(trouble(&route).contains("OpenConnect"));
        assert!(openconnect::login(&gateway).is_err());
        let off = Gateway { server: "https://vpn.beispiel-uni.example/x".into(), ..gateway };
        assert_eq!(openconnect::Login::spawn(&rig.program(), &off).err().map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied));
        rig.finish();
    }

    #[test]
    fn the_cookie_is_reused_after_idle_and_renewed_when_rejected() {
        let rig = Rig::new("reuse-code", "code", Some(Duration::from_millis(400)), 0);
        let mut login = openconnect::login(&rig.gateway).unwrap();
        let Step::Ask(Ask::Code { .. }) = drive(&mut login) else { panic!("no code") };
        login.answer("123456");
        let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
        drop(login);
        openconnect::remember(&rig.gateway, cookie);
        assert_eq!(rig.runs(1), 1);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        wait_until(|| !rig.relay.running() && rig.signals() == ["SIGHUP"]);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        wait_until(|| !rig.relay.running() && rig.signals() == ["SIGHUP"; 2]);
        assert_eq!((rig.runs(1), rig.runs(2)), (1, 2));
        rig.finish();

        let rig = Rig::new("reuse-plain", "plain", Some(Duration::from_millis(400)), 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        wait_until(|| !rig.relay.running() && rig.signals() == ["SIGINT"]);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        wait_until(|| !rig.relay.running());
        assert_eq!((rig.runs(1), rig.runs(2)), (2, 2));
        rig.finish();

        let rig = Rig::new("reuse-rejected", "plain,rejectcookie-once", Some(Duration::from_millis(400)), 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        assert_eq!((rig.runs(1), rig.runs(2)), (2, 2));
        wait_until(|| !rig.relay.running());
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        assert_eq!((rig.runs(1), rig.runs(2)), (3, 3));
        rig.finish();
    }

    #[test]
    fn no_openconnect_process_survives() {
        let rig = Rig::new("survive", "plain", None, 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        let pid = rig.pid(2);
        assert!(alive(pid));
        rig.finish();
        wait_until(|| !alive(pid));
        assert_eq!(rig.signals(), ["SIGINT"]);

        let rig = Rig::new("abrupt", "plain", None, 0);
        let mut login = openconnect::login(&rig.gateway).unwrap();
        let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
        drop(login);
        let door = Door::open_with(Some(&bridge_wrapper())).unwrap();
        let mut session = openconnect::spawn_tunnel(&rig.program(), &rig.gateway, &cookie, &door).unwrap();
        let (stream, hello) = rt().block_on(door.accept(Duration::from_secs(20))).unwrap();
        assert!(hello.link().is_some());
        assert!(alive(rig.pid(2)));
        drop(stream);
        assert!(session.exited(Duration::from_secs(8)));
        assert_eq!(rig.signals(), ["SIGTERM"]);
        assert!(!alive(rig.pid(2)));
        drop(session);

        rig.finish();
    }

    #[test]
    fn a_second_password_or_a_passcode_is_a_code_question() {
        for (name, scenario, label) in [("second", "second-password", "Second Password"), ("passcode", "passcode", "Passcode")] {
            let rig = Rig::new(name, scenario, None, 0);
            assert!(rig.login().is_err());
            assert_eq!(openconnect::pending(&rig.gateway), Some(Ask::Code { label: label.into() }));
            assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::NeedsYou));
            assert!(rig.login().is_err());
            assert_eq!((rig.runs(1), rig.runs(2)), (1, 0));
            let mut login = openconnect::login(&rig.gateway).unwrap();
            assert_eq!(drive(&mut login), Step::Ask(Ask::Code { label: label.into() }));
            login.answer("123456");
            let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
            assert!(cookie.needed_code);
            drop(login);
            openconnect::remember(&rig.gateway, cookie);
            assert_eq!(rig.login().unwrap(), mock::TOKEN);
            assert_eq!(rig.relay.health.lock().unwrap().problem, None);
            let mut wrong = openconnect::login(&rig.gateway).unwrap();
            assert!(matches!(drive(&mut wrong), Step::Ask(Ask::Code { .. })));
            wrong.answer("000000");
            assert_eq!(drive(&mut wrong), Step::Failed(Fail::WrongPassword));
            rig.finish();
        }
    }

    #[test]
    fn a_changed_certificate_asks_again_with_its_new_pin() {
        let rig = Rig::new("cert-changed", "cert-changed", None, 0);
        let old = Gateway { pin: "pin-sha256:OLDPIN=".into(), ..rig.gateway.clone() };
        let mut login = openconnect::login(&old).unwrap();
        assert_eq!(drive(&mut login), Step::Ask(Ask::Trust { pin: "pin-sha256:FAKEPIN=".into(), changed: true }));
        drop(login);
        let access = Access::OpenConnect { gateway: old };
        let route = route_for(&access, Some(&rig.relay)).unwrap();
        assert!(login_with(&rig.site, USER, PASSWORD, Some(&route)).is_err());
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::NeedsTrust));
        assert!(login_with(&rig.site, USER, PASSWORD, Some(&route)).is_err());
        assert_eq!(rig.runs(1), 2);
        let trusted = Gateway { pin: "pin-sha256:FAKEPIN=".into(), ..rig.gateway.clone() };
        let mut login = openconnect::login(&trusted).unwrap();
        assert!(matches!(drive(&mut login), Step::Done(_)));
        rig.finish();
    }

    #[test]
    fn questions_nobody_can_answer_end_the_silent_start_once() {
        for (name, scenario) in [("silent-prompt", "silent-prompt"), ("odd", "odd"), ("unreachable", "unreachable")] {
            let rig = Rig::new(name, scenario, None, 0);
            for _ in 0..3 {
                assert!(rig.login().is_err());
            }
            assert_eq!((rig.runs(1), rig.runs(2)), (1, 0), "{scenario}");
            let problem = rig.relay.health.lock().unwrap().problem;
            match scenario {
                "silent-prompt" => {
                    assert_eq!(openconnect::pending(&rig.gateway), Some(Ask::Code { label: "Token".into() }));
                    assert_eq!(problem, Some(Problem::NeedsYou));
                    let mut login = openconnect::login(&rig.gateway).unwrap();
                    assert_eq!(drive(&mut login), Step::Ask(Ask::Code { label: "Token".into() }));
                }
                _ => assert_eq!(problem, Some(Problem::NoGateway)),
            }
            openconnect::saved(&rig.gateway);
            assert!(rig.login().is_err());
            assert_eq!(rig.runs(1), if scenario == "silent-prompt" { 3 } else { 2 }, "{scenario}");
            rig.finish();
        }
    }

    #[test]
    fn dropping_the_tunnel_does_not_wait_for_the_program() {
        let rig = Rig::new("stubborn", "stubborn", None, 0);
        let mut login = openconnect::login(&rig.gateway).unwrap();
        let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
        drop(login);
        let door = Door::open_with(Some(&bridge_wrapper())).unwrap();
        let session = openconnect::spawn_tunnel(&rig.program(), &rig.gateway, &cookie, &door).unwrap();
        let (stream, _) = rt().block_on(door.accept(Duration::from_secs(20))).unwrap();
        let pid = rig.pid(2);
        let started = Instant::now();
        drop(session);
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        assert!(alive(pid));
        drop(stream);
        wait_until(|| !alive(pid));
    }

    fn spawn_bridge(door: &Door, daemon_pid: i32, script: &str) -> (std::process::Child, std::os::unix::net::UnixDatagram) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let (mine, theirs) = std::os::unix::net::UnixDatagram::pair().unwrap();
        let fd = theirs.as_raw_fd();
        let mut command = std::process::Command::new("/bin/sh");
        command.arg("-c").arg(script).arg(bridge_wrapper());
        command.envs(door.env()).env("TUNTAP_SOCKET_FD", fd.to_string()).env("ifconfig_local", "10.77.0.2").env("daemon_pid", daemon_pid.to_string());
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(fd, libc::F_SETFD, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(theirs);
        (child, mine)
    }

    #[test]
    fn the_bridge_only_ends_the_program_it_belongs_to() {
        let door = Door::open_with(Some(&bridge_wrapper())).unwrap();
        let (mut parent, mine) = spawn_bridge(&door, 0, "daemon_pid=$$; export daemon_pid; \"$0\"; true");
        let (stream, hello) = rt().block_on(door.accept(Duration::from_secs(20))).unwrap();
        assert!(hello.link().is_some());
        drop(stream);
        let until = Instant::now() + Duration::from_secs(10);
        while parent.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "the parent program was not ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(mine);

        let door = Door::open_with(Some(&bridge_wrapper())).unwrap();
        let mut victim = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let victim_pid = i32::try_from(victim.id()).unwrap();
        let (mut gone, mine) = spawn_bridge(&door, victim_pid, "\"$0\" & exit 0");
        let (stream, _) = rt().block_on(door.accept(Duration::from_secs(20))).unwrap();
        assert!(gone.wait().unwrap().success());
        drop(stream);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(victim.try_wait().unwrap().is_none(), "a program that is not the parent was ended");
        victim.kill().unwrap();
        victim.wait().unwrap();
        drop(mine);
    }

    #[test]
    fn secrets_never_reach_the_command_line() {
        for (name, scenario) in [("secrets-plain", "plain"), ("secrets-code", "code")] {
            let rig = Rig::new(name, scenario, None, 0);
            if scenario == "code" {
                let mut login = openconnect::login(&rig.gateway).unwrap();
                let Step::Ask(Ask::Code { .. }) = drive(&mut login) else { panic!("no code") };
                login.answer("123456");
                let Step::Done(cookie) = drive(&mut login) else { panic!("no cookie") };
                drop(login);
                openconnect::remember(&rig.gateway, cookie);
            }
            assert_eq!(rig.login().unwrap(), mock::TOKEN);
            rig.finish();
            wait_until(|| !rig.signals().is_empty());
            let log = rig.fake.lines().join("\n");
            let cookies = std::fs::read_to_string(format!("{}.cookies", rig.fake.log.display())).unwrap();
            assert!(!cookies.trim().is_empty());
            for secret in ["geheim", "123456", "fakecookie", "student"].into_iter().chain(cookies.lines()) {
                assert!(!log.contains(secret), "{secret} in {log}");
            }
            let phase_one = rig.fake.lines().into_iter().find(|l| l.starts_with("run phase=1 ")).unwrap();
            assert!(phase_one.ends_with(&format!("--protocol=anyconnect --authenticate --non-inter --passwd-on-stdin --no-external-auth -- {}", rig.gateway.server)), "{phase_one}");
            let phase_two = rig.fake.lines().into_iter().find(|l| l.starts_with("run phase=2 ")).unwrap();
            assert!(phase_two.contains("--cookie-on-stdin --servercert pin-sha256:FAKEPIN= --resolve vpn.uni-netz.test:127.0.0.1 --script-tun --script exec \"$SCHRUMBI_BRIDGE_EXE\" --reconnect-timeout 30 -- https://vpn.uni-netz.test/"), "{phase_two}");
        }
    }
}

const KEY_LINE: &str = "SECRETKEYLINE0123456789";

fn ovpn_text(extra: &str) -> String {
    format!("client\ndev tun\nproto udp\nremote vpn.uni-netz.test 1194\nauth-user-pass\n{extra}<ca>\n-----BEGIN CERTIFICATE-----\nQ0VSVEZJS0FU\n-----END CERTIFICATE-----\n</ca>\n<key>\n-----BEGIN PRIVATE KEY-----\n{KEY_LINE}\n-----END PRIVATE KEY-----\n</key>\n")
}

#[test]
fn openvpn_lines_are_split_like_openvpn_does() {
    assert_eq!(openvpn::tokens("up \"a b\" c # x"), ["up", "a b", "c"]);
    assert_eq!(openvpn::tokens("  \t--Up\t'x y'  "), ["--Up", "x y"]);
    assert_eq!(openvpn::tokens("\"q\\\"r\" a\\ b"), ["q\"r", "a b"]);
    assert_eq!(openvpn::tokens("\"up\" x"), ["up", "x"]);
    assert_eq!(openvpn::tokens("\"plugin\"/tmp/evil.so"), ["plugin", "/tmp/evil.so"]);
    assert_eq!(openvpn::tokens("'route-up'/tmp/x.sh"), ["route-up", "/tmp/x.sh"]);
    assert_eq!(openvpn::tokens("\"remote\"evil.host 1"), ["remote", "evil.host", "1"]);
    assert_eq!(openvpn::tokens("remote\"x 1"), ["remote\"x", "1"]);
    assert_eq!(openvpn::tokens("a\u{85}b\u{a0}c"), ["a\u{85}b\u{a0}c"]);
    assert_eq!(openvpn::tokens("a\u{b}b\u{c}c"), ["a", "b", "c"]);
    assert_eq!(openvpn::tokens("x 'a\\b' y#z"), ["x", "a\\b", "y#z"]);
    assert!(openvpn::tokens("u\\p x").is_empty() && openvpn::tokens("\"offen").is_empty() && openvpn::tokens("'offen").is_empty());
    assert!(openvpn::tokens("# nur Kommentar").is_empty() && openvpn::tokens(";up x").is_empty() && openvpn::tokens("").is_empty());
    assert_eq!(openvpn::quote("a\"b\\c\n"), "\"a\\\"b\\\\c\"");
}

fn university_file() -> String {
    let mut text = String::from("# Uni-Netz\nclient\ndev tun\nproto udp\nremote vpn.uni-netz.test 1194 udp\nremote-random\nresolv-retry infinite\nnobind\npersist-key\npersist-tun\nremote-cert-tls server\ncipher AES-256-GCM\nauth SHA256\nverb 3\nmute 20\nauth-user-pass\nreneg-sec 0\nkeepalive 10 60\nkey-direction 1\ntls-version-min 1.2\ncompress lz4-v2\nhttp-proxy proxy.uni-netz.test 3128\n");
    text.push_str("<ca>\n-----BEGIN CERTIFICATE-----\nQ0VSVEZJS0FU\n-----END CERTIFICATE-----\n</ca>\n<tls-crypt>\nVEFSTEtFWQ==\n</tls-crypt>\n<connection>\nremote b.uni-netz.test 443 tcp\nconnect-retry 5\nup /bin/evil\n<tls-auth>\nQUJD\n</tls-auth>\n</connection>\n");
    text
}

#[test]
fn the_config_filter_keeps_what_a_university_file_needs_and_adds_the_bridge() {
    let kept = openvpn::filtered(&university_file()).unwrap();
    assert_eq!(
        kept,
        "client\nproto udp\nremote vpn.uni-netz.test 1194 udp\nremote-random\nresolv-retry infinite\nnobind\npersist-key\nremote-cert-tls server\ncipher AES-256-GCM\nauth SHA256\nverb 3\nmute 20\nreneg-sec 0\nkeepalive 10 60\nkey-direction 1\ntls-version-min 1.2\ncompress lz4-v2\nhttp-proxy proxy.uni-netz.test 3128\n<ca>\n-----BEGIN CERTIFICATE-----\nQ0VSVEZJS0FU\n-----END CERTIFICATE-----\n</ca>\n<tls-crypt>\nVEFSTEtFWQ==\n</tls-crypt>\n<connection>\nremote b.uni-netz.test 443 tcp\nconnect-retry 5\n<tls-auth>\nQUJD\n</tls-auth>\n</connection>\n"
    );
    assert!(!cfg!(unix) || matches!(detect(&university_file(), Some("uni.ovpn")), Detected::Ready(_)));

    let evil = "client\nremote vpn.uni-netz.test 1194\nup /bin/evil\nscript-security 3\nplugin x\nmanagement 1.2.3.4 1\nsetenv X y\n--up /bin/evil2\n\"down\" /bin/evil3\nUP /bin/evil4\nroute-up /bin/evil6\n \t Client-Connect /bin/evil7\nauth-user-pass pw.txt\ndev tun\ndev-node /dev/tun0\nlog /tmp/x\npkcs11-providers /tmp/evil.so\nverb 3\n<up>\nfoo\n</up>\n<ca>\n</ca> junk\nup /bin/evil8\n<key>\nup /bin/evil\nsetenv KEPT value\n</key>\n<tls-auth>\nscript-security 3\n</tls-auth>\nauth-retry nointeract\nauth-nocache\npull-filter accept \"redirect-gateway\"\npull-filter ignore \"dhcp-option\"\nhttp-proxy h 3128 pw.txt\nsocks-proxy h 1080 pw.txt\nreplay-persist ~/x.md\ntls-crypt-v2-verify /tmp/x.sh\nclient-crresponse /tmp/x.sh\nstatic-challenge \"Code bitte\" 1\n";
    let kept = openvpn::filtered(evil).unwrap();
    for n in 2..=8 {
        assert!(!kept.contains(&format!("/bin/evil{n}")), "{n}: {kept}");
    }
    for gone in [
        "plugin", "management", "setenv X y", "dev tun", "dev-node", "log /tmp/x", "pw.txt", "evil.so", "foo", "<up>", "auth-retry", "auth-nocache", "accept", "http-proxy h", "socks-proxy", "replay-persist", "~/x.md", "tls-crypt-v2-verify", "client-crresponse", "/tmp/x.sh",
    ] {
        assert!(!kept.contains(gone), "{gone}: {kept}");
    }
    assert_eq!(kept.matches("up /bin/evil\n").count(), 1);
    assert!(kept.contains("<key>\nup /bin/evil\nsetenv KEPT value\n</key>\n") && kept.contains("<tls-auth>\nscript-security 3\n</tls-auth>\n"));
    assert!(kept.contains("client\nremote vpn.uni-netz.test 1194\n") && kept.contains("verb 3\n") && kept.contains("<ca>\n</ca>\n") && !kept.contains("junk"));
    assert!(kept.contains("pull-filter ignore dhcp-option\n") && kept.contains("static-challenge \"Code bitte\" 1\n"));
    assert_eq!(kept.matches("script-security").count(), 1);

    let runtime = openvpn::Runtime { bridge_exe: "/x y/schrumbi", bridge_socket: "/t/b.sock", token: "tok123", management: "/t/m.sock", login: true, passwords: true };
    let full = openvpn::assembled(evil, &runtime).unwrap();
    assert!(full.starts_with(&kept));
    let added: Vec<&str> = full.get(kept.len()..).unwrap_or_default().lines().filter(|l| !l.starts_with("up ")).collect();
    #[cfg(unix)]
    assert!(full.lines().any(|l| l.starts_with("up \"/") && l.ends_with("true\"")));
    assert_eq!(
        added,
        [
            "dev tun",
            "dev-node \"unix:/x y/schrumbi\"",
            "script-security 2",
            "setenv SCHRUMBI_BRIDGE_SOCKET \"/t/b.sock\"",
            "setenv SCHRUMBI_BRIDGE_TOKEN \"tok123\"",
            "management \"/t/m.sock\" unix",
            "management-client",
            "management-hold",
            "management-query-passwords",
            "auth-user-pass",
            "auth-retry interact",
            "auth-nocache",
            "pull-filter ignore \"redirect-gateway\"",
            "pull-filter ignore \"route-ipv6\"",
            "pull-filter ignore \"block-outside-dns\"",
            "route-noexec",
        ]
    );
    let quiet = openvpn::assembled("remote a.b 1\n", &openvpn::Runtime { login: false, passwords: false, ..runtime }).unwrap();
    assert!(!quiet.contains("management-query-passwords") && !quiet.contains("auth-user-pass") && !quiet.contains("auth-retry") && quiet.contains("management-hold"));
    assert!(openvpn::assembled("remote a.b 1", &openvpn::Runtime { login: false, passwords: false, ..runtime }).unwrap().starts_with("remote a.b 1\ndev tun\n"));
    assert!(openvpn::assembled("remote a.b 1\nplugin \"x\"\x00\n", &runtime).is_none());
}

#[test]
fn an_openvpn_file_that_could_be_read_two_ways_is_refused() {
    let sentence = |text: &str| !cfg!(unix) || matches!(detect(text, Some("x.ovpn")), Detected::Broken(m) if m.contains("nicht lesbar"));
    let long = format!("client\n<connection>\nremote vpn.uni.example 1194 udp\nhttp-proxy-option AGENT 'a{}' http-proxy evil.example 8080 /abs/path/file basic\n</connection>\n", "\\".repeat(114));
    assert!(long.lines().all(|l| l.len() < 250));
    assert!(sentence(&long), "a line that grows past OpenVPN's limit when written out");
    assert!(openvpn::filtered(&long).is_none());
    let base = "client\nremote vpn.uni-netz.test 1194\n";
    for bypass in [
        "remote\"x 1\n",
        "ignore-unknown-option plugin\n",
        "--ignore-unknown-option plugin\n",
        "setenv opt plugin /tmp/evil.so\n",
        "dev tap\n",
        "dev tap0\n",
        "dev-type tap\n",
        "verb 3 \u{fc}\n",
        "\u{85}plugin /tmp/evil.so\n",
        "<ca>\n</ca>\n\u{85}<key>\u{85}\n",
        "verb 3\u{0}\n",
        "<ca>\n</ca>\n<key>\nunbeendet\n",
        "<connection>\nremote a.b 1\nverb \u{e4}\n</connection>\n",
    ] {
        let text = format!("{base}{bypass}");
        assert!(sentence(&text), "{bypass:?}");
        assert!(openvpn::filtered(&text).is_none() && openvpn::assembled(&text, &openvpn::Runtime { bridge_exe: "/b", bridge_socket: "/s", token: "t", management: "/m", login: false, passwords: false }).is_none(), "{bypass:?}");
    }
    for quoted in ["\"plugin\"/tmp/evil.so\n", "'route-up'/tmp/x.sh\n", "\"up\"\"/tmp/x.sh\"\n"] {
        let kept = openvpn::filtered(&format!("{base}{quoted}")).unwrap();
        assert!(!kept.contains("plugin") && !kept.contains("route-up") && !kept.contains("x.sh") && !kept.contains("evil"), "{quoted:?}: {kept}");
    }
    let chunked = format!("{base}<ca>\n{}</ca>\nplugin /tmp/evil.so\n</ca>\n", "A".repeat(255));
    assert!(sentence(&chunked) && openvpn::filtered(&chunked).is_none());
    let long_option = format!("{base}verb {}\n", "9".repeat(250));
    assert!(sentence(&long_option));
    assert!(openvpn::filtered(&format!("{base}<ca>\n{}\n</ca>\n", "A".repeat(249))).is_some());
    assert!(openvpn::filtered(&format!("{base}<ca>\n{}\n</ca>\n", "A".repeat(250))).is_none());
    assert!(openvpn::filtered(&format!("{base}<ca>\n\u{fc}\u{85}\n</ca>\n")).is_some());
    assert!(openvpn::filtered(&format!("\u{feff}{base}")).is_some());
    assert!(!cfg!(unix) || matches!(detect(&format!("{base}dev tun\n"), None), Detected::Ready(_)));
    assert!(!cfg!(unix) || matches!(detect(&format!("{base}dev tun0\ndev-type tun\n"), None), Detected::Ready(_)));

    let shut = format!("{base}<ca>\n</CA>\nplugin /tmp/evil.so\n</ca>\n");
    let kept = openvpn::filtered(&shut).unwrap();
    assert!(kept.ends_with("<ca>\n</CA>\nplugin /tmp/evil.so\n</ca>\n"), "{kept}");
    let after = openvpn::filtered(&format!("{base}<ca>\n\t </ca> plugin /tmp/evil.so\nplugin /tmp/evil.so\n")).unwrap();
    assert_eq!(after, "client\nremote vpn.uni-netz.test 1194\n<ca>\n</ca>\n");
    let fenced = format!("{base}\"remote\"evil.beispiel-uni.example 1194\n'http-proxy'proxy.beispiel-uni.example 3128\n\"socks-proxy\"socks.beispiel-uni.example\n");
    assert_eq!(openvpn::outer_hosts(&fenced), ["vpn.uni-netz.test", "evil.beispiel-uni.example", "proxy.beispiel-uni.example", "socks.beispiel-uni.example"]);
    assert_eq!(openvpn::remote_hosts(&fenced), ["vpn.uni-netz.test", "evil.beispiel-uni.example"]);
    assert_eq!(openvpn::remote_hosts("<connection>\n\"remote\"a.uni 1\n</connection>\n--remote b.uni\n"), ["a.uni", "b.uni"]);
}

#[test]
fn what_an_openvpn_file_asks_for_is_read_from_it() {
    let plain = ovpn_text("");
    assert!(openvpn::needs_login(&plain) && !openvpn::needs_login("remote a.b 1\n") && openvpn::needs_login("remote a.b 1\n--auth-user-pass\n") && openvpn::needs_login("remote a.b 1\n<auth-user-pass>\nu\np\n</auth-user-pass>\n"));
    assert!(!openvpn::passwords(&plain) && openvpn::passwords("<key>\n-----BEGIN ENCRYPTED PRIVATE KEY-----\nx\n</key>\n") && openvpn::passwords("<pkcs12>\nx\n</pkcs12>\n"));
    assert_eq!(openvpn::remote_hosts("<connection>\nremote a.uni 1194 udp\n</connection>\nremote b.uni\n#remote c.uni\n"), ["a.uni", "b.uni"]);
    assert_eq!(openvpn::outer_hosts("remote a.uni 1\nhttp-proxy proxy.uni 3128\nsocks-proxy s.uni\n"), ["a.uni", "proxy.uni", "s.uni"]);
    let secrets = openvpn::secret_lines("<key>\n  K1\n\nK2\n</key>\n<tls-crypt>\nT1\n</tls-crypt>\n<ca>\nCA1\n</ca>\n<secret>\nS1\n</secret>\n");
    assert_eq!(secrets, ["K1", "K2", "T1", "S1"]);
}

#[cfg(unix)]
mod openvpn_flow {
    use std::net::SocketAddr;

    use super::openconnect_flow::{bridge_wrapper, helper_args};
    use super::super::external::{self, Found};
    use super::super::openconnect::{Ask, Fail};
    use super::super::openvpn::{self, Env, Step};
    use super::super::stack::Problem;
    use super::*;
    use crate::core::moodle::mock::{FakeGateway, Launch, fake_gateway};

    struct Rig {
        #[allow(dead_code)]
        server: mock::Server,
        site: Site,
        fake: FakeGateway,
        vpn: OpenVpn,
        relay: relay::Relay,
    }

    impl Rig {
        fn new(name: &str, scenario: &str, idle: Option<Duration>, big: u64) -> Rig {
            let (server, site) = vpn_mock(big);
            let moodle: SocketAddr = server.direct.trim_start_matches("http://").parse().unwrap();
            let launch = Launch { exe: std::env::current_exe().unwrap(), args: helper_args(), libtest: true, scenario: Some(scenario.to_string()) };
            let fake = fake_gateway(moodle, launch).unwrap();
            let vpn = OpenVpn { name: format!("{name}.ovpn"), config: ovpn_text(""), user: "student".into(), password: "geheim".into() };
            openvpn::use_in_tests(&vpn.name, Env { program: Some(fake.bin.join("openvpn")), bridge_exe: Some(bridge_wrapper()) });
            Rig { server, site, fake, vpn, relay: relay::Relay::open(idle).unwrap() }
        }

        fn access(&self) -> Access {
            Access::OpenVpn { vpn: self.vpn.clone() }
        }

        fn route(&self) -> Route {
            route_for(&self.access(), Some(&self.relay)).unwrap()
        }

        fn program(&self) -> std::path::PathBuf {
            self.fake.bin.join("openvpn")
        }

        fn runs(&self) -> usize {
            self.fake.lines().iter().filter(|l| l.starts_with("run phase=2 ")).count()
        }

        fn signals(&self) -> Vec<String> {
            self.fake.lines().iter().filter_map(|l| l.strip_prefix("signal ")).map(|l| l.rsplit(' ').next().unwrap_or_default().to_string()).collect()
        }

        fn pid(&self, prefix: &str) -> i32 {
            let line = self.fake.lines().into_iter().rev().find(|l| l.starts_with(prefix)).unwrap();
            line.split_whitespace().find_map(|w| w.strip_prefix("pid=")).unwrap().parse().unwrap()
        }

        fn login(&self) -> Result<String, Error> {
            login_with(&self.site, USER, PASSWORD, Some(&self.route()))
        }

        fn finish(&self) {
            self.relay.set_tunnel(None);
        }
    }

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn drive(session: &mut openvpn::Session) -> Step {
        session.next(Duration::from_secs(20))
    }

    fn executable(path: &std::path::Path, script: &str) {
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn openvpn_version_is_read() {
        let rig = Rig::new("version", "plain", None, 0);
        match external::probe_openvpn(&rig.program()) {
            Found::Ready { path, version, protocols } => {
                assert_eq!((path, version), (rig.program(), (2, 7)));
                assert!(protocols.is_empty());
            }
            other => panic!("{other:?}"),
        }
        let old = scratch("old-openvpn").join("openvpn");
        executable(&old, "#!/bin/sh\necho 'OpenVPN 2.6.8 x86_64-pc-linux-gnu [SSL (OpenSSL)]'\nexit 1\n");
        assert!(matches!(external::probe_openvpn(&old), Found::TooOld { version: (2, 6), .. }));
        executable(&old, "#!/bin/sh\necho 'OpenVPN 2.7.0 x86_64-pc-linux-gnu'\nexit 1\n");
        assert!(matches!(external::probe_openvpn(&old), Found::Ready { version: (2, 7), .. }));
        executable(&old, "#!/bin/sh\necho 'OpenVPN 3.1 something'\nexit 1\n");
        assert!(matches!(external::probe_openvpn(&old), Found::Ready { version: (3, 1), .. }));
        executable(&old, "#!/bin/sh\necho 'OpenConnect version v9.12'\n");
        assert!(matches!(external::probe_openvpn(&old), Found::Missing { .. }));
        assert!(matches!(external::probe_openvpn(&old.with_file_name("fehlt")), Found::Missing { .. }));
        let brew = scratch("brew-openvpn").join("brew");
        executable(&brew, "#!/bin/sh\necho 'Error: kaputt'\nexit 1\n");
        assert_eq!(external::install_openvpn(&brew).unwrap_err().to_string(), "Error: kaputt");
        executable(&brew, "#!/bin/sh\n[ \"$*\" = \"install openvpn\" ] && [ \"$HOMEBREW_NO_AUTO_UPDATE\" = 1 ]\n");
        external::install_openvpn(&brew).unwrap();
        assert!(external::install_openvpn(&brew.with_file_name("fehlt")).is_err());
        assert!(external::OPENVPN_GUIDE_MAC.starts_with("https://") && external::OPENVPN_GUIDE_LINUX.starts_with("https://"));
        assert!(system_wide_text().contains("VPN-Programm"));
    }

    #[test]
    fn openvpn_files_are_recognised_and_external_files_refused() {
        let text = ovpn_text("");
        let Detected::Ready(access @ Access::OpenVpn { .. }) = detect(&text, Some("uni.ovpn")) else { panic!("not recognised") };
        let Access::OpenVpn { vpn } = &access else { panic!() };
        assert_eq!((vpn.name.as_str(), vpn.config.as_str(), vpn.host().as_str()), ("uni.ovpn", text.as_str(), "vpn.uni-netz.test"));
        assert!(vpn.needs_login() && vpn.user.is_empty() && vpn.password.is_empty());
        assert!(access.summary().contains("uni.ovpn") && access.detail().is_some_and(|d| d.contains("vpn.uni-netz.test")));
        assert!(matches!(detect(&text, None), Detected::Ready(a) if !a.summary().contains('(')));
        let keyed = OpenVpn { password: "geheim".into(), ..vpn.clone() };
        let secrets = Access::OpenVpn { vpn: keyed.clone() }.secrets();
        assert!(secrets.iter().any(|s| s == KEY_LINE) && secrets.iter().any(|s| s == "geheim") && !secrets.iter().any(|s| s == "Q0VSVEZJS0FU"));
        let shown = format!("{keyed:?} {:?}", Access::OpenVpn { vpn: keyed.clone() });
        assert!(!shown.contains(KEY_LINE) && !shown.contains("geheim") && !shown.contains("BEGIN"), "{shown}");
        let json = serde_json::to_string(&Access::OpenVpn { vpn: keyed.clone() }).unwrap();
        assert!(json.contains("\"kind\":\"openvpn\""));
        assert_eq!(serde_json::from_str::<Access>(&json).unwrap(), Access::OpenVpn { vpn: keyed });
        assert!(serde_json::from_str::<Access>(&json.replace(",\"user\":\"\",\"password\":\"geheim\"", "")).is_ok());

        for external in ["ca ca.crt", "cert x.crt", "key x.key", "tls-auth ta.key 1", "tls-crypt t.key", "auth-user-pass pw.txt", "pkcs12 x.p12", "secret s.key", "--ca \"mit leerzeichen.crt\""] {
            let got = detect(&format!("client\nremote vpn.uni.de 1194\n{external}\n"), Some("x.ovpn"));
            assert!(matches!(&got, Detected::Broken(m) if m.contains("weitere Dateien")), "{external}: {got:?}");
        }
        for inline in ["ca [inline]", "auth-user-pass", "dh none", "key-direction 1", "# ca datei.crt"] {
            assert!(matches!(detect(&format!("client\nremote vpn.uni.de 1194\n{inline}\n"), None), Detected::Ready(_)), "{inline}");
        }
        assert!(matches!(detect("client\n<connection>\nremote a.uni 1\n</connection>\n", None), Detected::Ready(Access::OpenVpn { vpn }) if vpn.host() == "a.uni"));
        for bare in ["client\ndev tun\nauth-user-pass\n", "irgendwas"] {
            assert!(matches!(detect(bare, Some("x.ovpn")), Detected::Broken(m) if m.contains("fehlt die VPN-Adresse")), "{bare}");
        }
    }

    #[test]
    fn login_through_openvpn_and_download() {
        let rig = Rig::new("download", "plain", None, 24 << 20);
        let route = rig.route();
        let token = login_with(&rig.site, USER, PASSWORD, Some(&route)).unwrap();
        assert_eq!(token, mock::TOKEN);
        assert!(rig.relay.running());
        let client = Client::with_route(rig.site.clone(), token, Some(route.clone()));
        let listing = client.listing(&AtomicBool::new(false)).unwrap();
        assert_eq!((listing.courses.len(), listing.files.len()), (2, 7));
        let dir = scratch("openvpn-download");
        for file in &listing.files {
            let started = Instant::now();
            let path = client.download(file, &dir, &file.name, &AtomicBool::new(false), |_| {}).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), file.size);
            if file.size == 24 << 20 {
                eprintln!("24 MiB through OpenVPN in {:?}", started.elapsed());
            }
        }
        assert_eq!(login_with(&rig.site, USER, "falsch", Some(&route)), Err(Error::WrongLogin));
        let health = rig.relay.health.lock().unwrap().clone();
        assert!(health.handshake.is_some() && health.problem.is_none() && health.bytes > 0);
        assert_eq!(rig.runs(), 1);
        assert!(test(&rig.access(), &rig.server.address, Some(&rig.relay)).is_ok());
        assert_eq!(rig.runs(), 1);
        assert!(rig.fake.lines().iter().any(|l| l == "config stdin=true"));
        rig.finish();
    }

    #[test]
    fn static_and_dynamic_challenges_are_asked() {
        for (name, scenario, label) in [("static", "sc", "Bitte Code eingeben"), ("static-concat", "sc-concat", "Bitte Code eingeben"), ("dynamic", "crv1", "Code aus der App")] {
            let rig = Rig::new(name, scenario, None, 0);
            assert!(rig.login().is_err());
            assert_eq!(openvpn::pending(&rig.vpn), Some(Ask::Code { label: label.into() }));
            assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::NeedsYou));
            assert!(trouble(&rig.route()).contains("Code"));
            assert!(rig.login().is_err());
            assert_eq!(rig.runs(), 1);
            let mut session = openvpn::login(&rig.vpn).unwrap();
            assert_eq!(drive(&mut session), Step::Ask(Ask::Code { label: label.into() }));
            session.answer("123456");
            assert_eq!(drive(&mut session), Step::Done);
            openvpn::adopt(&rig.vpn, session);
            assert!(openvpn::pending(&rig.vpn).is_none());
            assert_eq!(rig.login().unwrap(), mock::TOKEN);
            assert_eq!(rig.runs(), 2);
            let mut wrong = openvpn::login(&rig.vpn).unwrap();
            assert!(matches!(drive(&mut wrong), Step::Ask(Ask::Code { .. })));
            wrong.answer("000000");
            assert_eq!(drive(&mut wrong), Step::Failed(Fail::WrongPassword));
            drop(wrong);
            rig.finish();
        }
    }

    #[test]
    fn a_wrong_openvpn_password_is_tried_exactly_once() {
        let rig = Rig::new("wrongpw", "wrongpw", None, 0);
        let started = Instant::now();
        assert!(rig.login().is_err());
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::WrongPassword));
        assert!(trouble(&rig.route()).contains("Passwort"));
        wait_until(|| !rig.relay.running());
        assert!(rig.login().is_err());
        assert!(rig.login().is_err());
        assert_eq!(rig.runs(), 1);
        assert_eq!(rig.fake.lines().iter().filter(|l| l.starts_with("auth accepted=")).count(), 1);
        openvpn::saved(&rig.vpn);
        assert!(rig.login().is_err());
        assert_eq!(rig.runs(), 2);
        rig.finish();
    }

    #[test]
    fn a_missing_or_fenced_openvpn_is_one_calm_sentence() {
        let rig = Rig::new("missing", "plain", None, 0);
        let vpn = OpenVpn { name: "nobody.ovpn".into(), ..rig.vpn.clone() };
        openvpn::use_in_tests(&vpn.name, Env { program: Some(scratch("none").join("openvpn")), bridge_exe: None });
        let access = Access::OpenVpn { vpn: vpn.clone() };
        let route = route_for(&access, Some(&rig.relay)).unwrap();
        assert!(login_with(&rig.site, USER, PASSWORD, Some(&route)).is_err());
        assert_eq!(rig.relay.health.lock().unwrap().problem, Some(Problem::ProgramMissing));
        assert!(trouble(&route).contains("OpenVPN") && !trouble(&route).contains("OpenConnect"));
        assert!(openvpn::login(&vpn).err().is_some_and(|e| e.to_string().contains("OpenVPN")));
        let off = OpenVpn { name: "off.ovpn".into(), config: ovpn_text("").replace("vpn.uni-netz.test", "vpn.beispiel-uni.example"), ..vpn };
        openvpn::use_in_tests(&off.name, Env { program: Some(rig.program()), bridge_exe: None });
        assert_eq!(openvpn::login(&off).err().map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied));
        let proxied = OpenVpn { name: "proxied.ovpn".into(), config: ovpn_text("http-proxy proxy.beispiel-uni.example 3128\n"), ..off };
        openvpn::use_in_tests(&proxied.name, Env { program: Some(rig.program()), bridge_exe: None });
        assert_eq!(openvpn::login(&proxied).err().map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied));
        rig.finish();
    }

    #[test]
    fn no_openvpn_process_survives() {
        let rig = Rig::new("survive", "plain", None, 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        let (pid, tun) = (rig.pid("run phase=2 "), rig.pid("tun "));
        assert!(alive(pid) && alive(tun));
        rig.finish();
        wait_until(|| !alive(pid) && !alive(tun));
        assert_eq!(rig.signals(), ["SIGTERM"]);

        let rig = Rig::new("idle", "plain", Some(Duration::from_millis(400)), 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        let (pid, tun) = (rig.pid("run phase=2 "), rig.pid("tun "));
        wait_until(|| !rig.relay.running());
        wait_until(|| !alive(pid) && !alive(tun));
        assert_eq!(rig.signals(), ["SIGTERM"]);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        assert_eq!(rig.runs(), 2);
        rig.finish();

        let rig = Rig::new("abrupt", "plain", None, 0);
        let mut session = openvpn::login(&rig.vpn).unwrap();
        assert_eq!(drive(&mut session), Step::Done);
        let (stream, hello) = rt().block_on(session.door().accept(Duration::from_secs(20))).unwrap();
        assert!(hello.link().is_some());
        let (pid, tun) = (rig.pid("run phase=2 "), rig.pid("tun "));
        assert!(alive(pid));
        drop(stream);
        assert!(session.exited(Duration::from_secs(8)));
        assert_eq!(rig.signals(), ["SIGTERM"]);
        wait_until(|| !alive(pid) && !alive(tun));
        drop(session);
    }

    #[test]
    fn a_web_page_or_a_unanswerable_failure_ends_the_silent_start_once() {
        for (name, scenario) in [("crtext", "crtext"), ("webauth", "webauth"), ("fatal", "fatal-after-auth"), ("leak-once", "leak")] {
            let rig = Rig::new(name, scenario, None, 0);
            for _ in 0..3 {
                assert!(rig.login().is_err());
            }
            assert_eq!(rig.runs(), 1, "{scenario}");
            let problem = rig.relay.health.lock().unwrap().problem;
            match scenario {
                "crtext" => {
                    assert_eq!(openvpn::pending(&rig.vpn), Some(Ask::Code { label: "Bitte Code eingeben".into() }));
                    assert_eq!(problem, Some(Problem::NeedsYou));
                    let mut session = openvpn::login(&rig.vpn).unwrap();
                    assert_eq!(drive(&mut session), Step::Ask(Ask::Code { label: "Bitte Code eingeben".into() }));
                    session.answer("123456");
                    assert_eq!(drive(&mut session), Step::Done);
                    openvpn::adopt(&rig.vpn, session);
                    assert_eq!(rig.login().unwrap(), mock::TOKEN);
                    assert_eq!(rig.runs(), 2);
                    let mut wrong = openvpn::login(&rig.vpn).unwrap();
                    assert!(matches!(drive(&mut wrong), Step::Ask(Ask::Code { .. })));
                    wrong.answer("000000");
                    assert!(matches!(drive(&mut wrong), Step::Failed(_)));
                    drop(wrong);
                    rig.finish();
                    continue;
                }
                "webauth" => {
                    assert_eq!(problem, Some(Problem::VendorOnly));
                    assert!(trouble(&rig.route()).contains("VPN-Programm"));
                    let mut session = openvpn::login(&rig.vpn).unwrap();
                    assert_eq!(drive(&mut session), Step::Failed(Fail::VendorOnly));
                }
                _ => assert_eq!(problem, Some(Problem::NoGateway)),
            }
            openvpn::saved(&rig.vpn);
            assert!(rig.login().is_err());
            let runs = rig.runs();
            assert_eq!(runs, if scenario == "webauth" { 3 } else { 2 }, "{scenario}");
            rig.finish();
        }
    }

    #[test]
    fn a_session_that_asks_for_the_password_again_ends() {
        let rig = Rig::new("reauth", "reauth", None, 0);
        assert_eq!(rig.login().unwrap(), mock::TOKEN);
        let (pid, tun) = (rig.pid("run phase=2 "), rig.pid("tun "));
        let started = Instant::now();
        while (alive(pid) || alive(tun)) && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        wait_until(|| rig.relay.health.lock().unwrap().problem == Some(Problem::LinkGone));
        let signals = rig.signals();
        assert!(!signals.is_empty() && signals.iter().all(|s| s == "SIGTERM"), "{signals:?}");
        assert!(!rig.fake.lines().iter().any(|l| l.starts_with("auth accepted=") && l != "auth accepted=true"));
        rig.finish();
    }

    #[test]
    fn dropping_a_session_does_not_wait_for_the_program() {
        let rig = Rig::new("stubborn", "stubborn", None, 0);
        let mut session = openvpn::login(&rig.vpn).unwrap();
        assert_eq!(drive(&mut session), Step::Done);
        let (pid, tun) = (rig.pid("run phase=2 "), rig.pid("tun "));
        let started = Instant::now();
        drop(session);
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        assert!(alive(pid));
        wait_until(|| !alive(pid) && !alive(tun));
    }

    #[test]
    fn a_remote_hidden_behind_quotes_is_still_fenced() {
        let rig = Rig::new("quoted", "plain", None, 0);
        let base = OpenVpn { name: "quoted-remote.ovpn".into(), config: ovpn_text("\"remote\"evil.beispiel-uni.example 1194\n"), ..rig.vpn.clone() };
        openvpn::use_in_tests(&base.name, Env { program: Some(rig.program()), bridge_exe: None });
        assert_eq!(openvpn::login(&base).err().map(|e| e.kind()), Some(std::io::ErrorKind::PermissionDenied));
        let unreadable = OpenVpn { name: "unreadable.ovpn".into(), config: ovpn_text("ignore-unknown-option plugin\n"), ..rig.vpn.clone() };
        openvpn::use_in_tests(&unreadable.name, Env { program: Some(rig.program()), bridge_exe: None });
        assert_eq!(openvpn::login(&unreadable).err().map(|e| e.kind()), Some(std::io::ErrorKind::InvalidData));
        assert_eq!(rig.runs(), 0);
        rig.finish();
    }

    #[test]
    fn openvpn_secrets_never_reach_the_command_line_or_errors() {
        for (name, scenario) in [("secrets-plain", "plain"), ("secrets-code", "sc")] {
            let rig = Rig::new(name, scenario, None, 0);
            if scenario == "sc" {
                let mut session = openvpn::login(&rig.vpn).unwrap();
                assert!(matches!(drive(&mut session), Step::Ask(_)));
                session.answer("123456");
                assert_eq!(drive(&mut session), Step::Done);
                openvpn::adopt(&rig.vpn, session);
            }
            assert_eq!(rig.login().unwrap(), mock::TOKEN);
            rig.finish();
            wait_until(|| !rig.signals().is_empty());
            let log = rig.fake.lines().join("\n");
            for secret in ["geheim", "123456", KEY_LINE, "SCRV1", "CRV1", "SCHRUMBI_BRIDGE", "unix:", "student"] {
                assert!(!log.contains(secret), "{secret} in {log}");
            }
            let started = rig.fake.lines().into_iter().find(|l| l.starts_with("run phase=2 ")).unwrap();
            assert!(started.ends_with("argv=--config stdin"), "{started}");
            assert!(log.contains("config stdin=true"));
        }

        let rig = Rig::new("leak", "leak", None, 0);
        let mut session = openvpn::login(&rig.vpn).unwrap();
        let Step::Failed(Fail::Other(text)) = drive(&mut session) else { panic!("no failure") };
        assert!(!text.contains(KEY_LINE) && !text.contains("geheim") && text.contains("•••"), "{text}");
        drop(session);
        assert!(rig.login().is_err());
        let sentence = trouble(&rig.route());
        assert!(!sentence.contains(KEY_LINE) && !sentence.contains("geheim"), "{sentence}");
        let shown = test(&rig.access(), &rig.server.address, Some(&rig.relay)).unwrap_err();
        assert!(!shown.contains(KEY_LINE) && !shown.contains("geheim"), "{shown}");
        rig.finish();
    }
}
