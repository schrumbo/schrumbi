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
    assert_eq!(detect("client\ndev tun\nremote vpn.uni.de 1194\n<ca>\n</ca>", None), Detected::Unsupported(Unsupported::OpenVpn));
    assert_eq!(detect("irgendwas", Some("uni.ovpn")), Detected::Unsupported(Unsupported::OpenVpn));
    assert_eq!(detect("<?xml version=\"1.0\"?><AnyConnectProfile><ServerList><HostEntry><HostName>x</HostName></HostEntry></ServerList></AnyConnectProfile>", Some("p.xml")), Detected::Unsupported(Unsupported::AnyConnect));
    assert_eq!(detect("vpn.uni-beispiel.de", None), Detected::Unsupported(Unsupported::AnyConnect));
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
        assert!(matches!(detect(moodle, None), Detected::Broken(ref m) if m.contains("Adresse von Moodle")), "{moodle}");
    }
    assert!(matches!(detect("https://www.uni-beispiel.de/it/vpn", None), Detected::Broken(ref m) if m.contains("Webadresse")));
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
        let route = Route { proxy: ureq::Proxy::new(&relay.proxy_url()).unwrap(), outer: "127.0.0.1".into(), health: Some(relay.health.clone()) };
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
