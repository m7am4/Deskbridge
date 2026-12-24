// "Fix connection": gathers facts first, then turns them into plain words.
use crate::engine::{CALL_LIMIT, Engine, Phase};
use crate::firewall::{self, Verdict};
use crate::net::{self, Adapter, Category};
use crate::{APP_NAME, TCP_PORTS};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Good,
    Note,
    Problem,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fix {
    AllowFirewall,
    MakePrivate,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub level: Level,
    pub text: String,
    pub fix: Option<Fix>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Door {
    Open,
    Refused,
    Silent,
}

#[derive(Clone, Debug)]
pub struct Target {
    pub ip: Ipv4Addr,
    pub door: Door,
    pub awake: bool,
    pub same_network: bool,
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub adapters: Vec<Adapter>,
    pub networks: Vec<(String, Category)>,
    pub firewall: Option<firewall::Facts>,
    pub port: Option<u16>,
    pub self_test: bool,
    pub connected: bool,
    pub seen: usize,
    pub target: Option<Target>,
}

pub fn gather(engine: &Engine, typed: Option<(Ipv4Addr, Option<u16>)>) -> Facts {
    let _com = net::Com::start();
    engine.look_around();
    std::thread::sleep(Duration::from_millis(800));
    let snap = engine.snapshot();
    let adapters = net::real_adapters();
    let peer = engine.peer();
    let from_peer = peer.as_ref().and_then(|p| {
        snap.nearby.iter().find(|n| n.id == p.id()).map(|n| n.addr).or(p.addr)
    });
    let from_list = snap.nearby.first().map(|n| n.addr);
    let place = typed.filter(|_| peer.is_none()).map(|(ip, port)| (ip, port.unwrap_or(TCP_PORTS[0]))).or(from_peer.or(from_list).map(|a| (*a.ip(), a.port())));
    let knock = |ip: Ipv4Addr, port: u16| {
        match TcpStream::connect_timeout(&SocketAddr::from((ip, port)), CALL_LIMIT) {
            Ok(_) => Door::Open,
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => Door::Refused,
            Err(_) => Door::Silent,
        }
    };
    let target = place.map(|(ip, port)| {
        let same_network = net::adapters().iter().any(|a| net::same_network(a, ip));
        let door = knock(ip, port);
        let awake = door != Door::Silent || (same_network && net::arp_answers(ip)) || net::ping_answers(ip);
        Target { ip, door, awake, same_network }
    });
    let own = if engine.options.bind.is_unspecified() { Ipv4Addr::LOCALHOST } else { engine.options.bind };
    Facts {
        networks: net::networks(),
        firewall: firewall::read().ok(),
        self_test: snap.port.is_some_and(|p| knock(own, p) == Door::Open),
        port: snap.port,
        connected: matches!(snap.phase, Phase::Connected { .. }),
        seen: snap.nearby.len(),
        adapters,
        target,
    }
}

pub fn explain(f: &Facts) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut add = |level, text: String, fix| out.push(Finding { level, text, fix });
    // A working connection means nothing below is urgent.
    let bad = if f.connected { Level::Note } else { Level::Problem };
    if f.connected {
        add(Level::Good, "The two computers are connected.".into(), None);
    }

    // Network
    if f.adapters.is_empty() {
        add(Level::Problem, "This computer is not on any network. Connect it to the same Wi-Fi or router as the other one.".into(), None);
        return out;
    }
    let self_made = |a: &Adapter| a.ip.is_link_local();
    if f.adapters.iter().all(self_made) {
        add(bad, "This computer is plugged into a network, but the router gave it no address. Turn Wi-Fi off and on, or restart the router.".into(), None);
    } else {
        let ips: Vec<String> = f.adapters.iter().map(|a| format!("{} ({})", a.ip, a.name)).collect();
        add(Level::Good, format!("This computer is on the network. Its IP address: {}.", ips.join(", ")), None);
    }

    // Public or private
    let public: Vec<&str> = f.networks.iter().filter(|n| n.1 == Category::Public).map(|n| n.0.as_str()).collect();
    if !public.is_empty() {
        add(bad, format!(
            "Windows treats \"{}\" as a PUBLIC network, so it blocks calls from your other computer. If this is your own home network, press \"Make network private\".",
            public.join("\", \"")
        ), Some(Fix::MakePrivate));
    } else if !f.networks.is_empty() {
        add(Level::Good, "Windows treats this network as private, which is right for home.".into(), None);
    }

    // Firewall
    match &f.firewall {
        None => add(Level::Note, "Could not read the Windows Firewall settings.".into(), None),
        Some(w) if w.block_everything => add(bad,
            "Windows Firewall is set to block ALL incoming connections, even allowed apps. Open Windows Security > Firewall & network protection, choose the active network, and untick \"Blocks all incoming connections\".".into(), None),
        Some(w) if w.on_private == Verdict::Blocked => add(bad,
            format!("A Windows Firewall rule is blocking {APP_NAME}. Press \"Allow in firewall\" to switch that one rule off."), Some(Fix::AllowFirewall)),
        Some(w) if w.now == Verdict::Allowed => add(Level::Good, format!("Windows Firewall lets {APP_NAME} through."), None),
        Some(w) if !w.on => add(Level::Note, "Windows Firewall is off, so it is not the cause. Turning it back on is safer.".into(), None),
        Some(w) if w.on_private == Verdict::NoRule => add(bad,
            format!("Windows Firewall has no permission for {APP_NAME} yet. Press \"Allow in firewall\". It opens private networks only."), Some(Fix::AllowFirewall)),
        Some(_) => add(Level::Good, format!("{APP_NAME} is allowed on private networks. It starts to count once this network is private.")
            , None),
    }

    // Port
    let no_permission = f.firewall.as_ref().is_some_and(|w| w.on && w.on_private != Verdict::Allowed);
    match f.port {
        // The same cause as the firewall line above, so do not list it as a second problem.
        None if no_permission => {}
        None => add(bad, format!(
            "{APP_NAME} is not accepting calls on this computer. Close and reopen it. If that does not help, another program may be using ports {} to {}: restart this computer.",
            TCP_PORTS[0], TCP_PORTS[2]
        ), None),
        Some(p) if !f.self_test => add(bad, format!("{APP_NAME} opened port {p}, but a test call to it failed. A security program on this computer may be blocking it."), None),
        Some(p) => add(Level::Good, format!("{APP_NAME} is listening on port {p}."), None),
    }

    // The other computer
    match &f.target {
        None => add(Level::Problem, "No other computer with Deskbridge was found. Open Deskbridge on it, on the same Wi-Fi. If it still does not show up, type its IP address in the main window and press Fix connection again.".into(), None),
        Some(t) if t.door == Door::Open => add(Level::Good, format!("The other computer ({}) answers.", t.ip), None),
        Some(t) if t.door == Door::Refused => add(bad, format!("The other computer ({}) is on, but Deskbridge is not open there. Open it.", t.ip), None),
        Some(t) if t.awake => add(bad, format!(
            "The other computer ({}) is on and reachable, but Deskbridge gets no answer. Either it is not open there, or that computer's firewall blocks it. Open Deskbridge THERE and press Fix connection there.", t.ip
        ), None),
        Some(t) if !t.same_network => add(bad, format!(
            "The other computer ({}) is on a different network from this one ({}). Connect both to the same Wi-Fi, and not to a guest Wi-Fi.",
            t.ip, f.adapters.iter().map(|a| a.ip.to_string()).collect::<Vec<_>>().join(", ")
        ), None),
        Some(t) => add(bad, format!(
            "Nothing answers at {}. The other computer may be off or asleep, its IP address may have changed, or the router keeps devices apart (common on guest, school and hotel Wi-Fi).", t.ip
        ), None),
    }
    out
}

pub fn report(name: &str, findings: &[Finding]) -> String {
    let mut text = format!("{APP_NAME} {} on {name}\r\n\r\n", env!("CARGO_PKG_VERSION"));
    let problems = findings.iter().filter(|f| f.level == Level::Problem).count();
    text += &match problems {
        0 => "No problems found on this computer.\r\n\r\n".to_string(),
        1 => "1 problem found:\r\n\r\n".to_string(),
        n => format!("{n} problems found. Fix them from the top:\r\n\r\n"),
    };
    let mut sorted: Vec<&Finding> = findings.iter().collect();
    sorted.sort_by_key(|f| match f.level {
        Level::Problem => 0,
        Level::Note => 1,
        Level::Good => 2,
    });
    for f in sorted {
        let mark = match f.level {
            Level::Problem => "PROBLEM",
            Level::Note => "NOTE",
            Level::Good => "OK",
        };
        text += &format!("{mark}:  {}\r\n\r\n", f.text);
    }
    text.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            adapters: vec![Adapter { name: "Wi-Fi".into(), guid: String::new(), ip: Ipv4Addr::new(192, 168, 8, 14), prefix: 24, has_router: true }],
            networks: vec![("Home".into(), Category::Private)],
            firewall: Some(firewall::Facts { on: true, block_everything: false, now: Verdict::Allowed, on_private: Verdict::Allowed }),
            port: Some(47811),
            self_test: true,
            connected: false,
            seen: 1,
            target: Some(Target { ip: Ipv4Addr::new(192, 168, 8, 20), door: Door::Open, awake: true, same_network: true }),
        }
    }
    fn problems(f: &Facts) -> Vec<Finding> {
        explain(f).into_iter().filter(|x| x.level == Level::Problem).collect()
    }

    #[test]
    fn healthy_has_no_problems() {
        assert!(problems(&healthy()).is_empty());
    }

    #[test]
    fn public_network_offers_private() {
        let mut f = healthy();
        f.networks[0].1 = Category::Public;
        f.firewall.as_mut().unwrap().now = Verdict::NoRule;
        let p = problems(&f);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].fix, Some(Fix::MakePrivate));
    }

    #[test]
    fn missing_or_blocking_rule_offers_firewall_fix() {
        for v in [Verdict::NoRule, Verdict::Blocked] {
            let mut f = healthy();
            let w = f.firewall.as_mut().unwrap();
            (w.now, w.on_private) = (v, v);
            f.port = None;
            assert_eq!(problems(&f).len(), 1, "one cause, one problem");
            assert_eq!(problems(&f)[0].fix, Some(Fix::AllowFirewall));
        }
    }

    #[test]
    fn other_computer_cases_are_told_apart() {
        let say = |door, awake, same_network| {
            let mut f = healthy();
            f.target = Some(Target { ip: Ipv4Addr::new(10, 0, 0, 9), door, awake, same_network });
            problems(&f)[0].text.clone()
        };
        assert!(say(Door::Refused, true, true).contains("not open there"));
        assert!(say(Door::Silent, true, true).contains("firewall"));
        assert!(say(Door::Silent, false, true).contains("asleep"));
        assert!(say(Door::Silent, false, false).contains("different network"));
    }

    #[test]
    fn a_working_connection_is_never_called_a_problem() {
        let mut f = healthy();
        f.connected = true;
        f.networks[0].1 = Category::Public;
        f.target.as_mut().unwrap().door = Door::Silent;
        assert!(problems(&f).is_empty());
    }

    #[test]
    fn no_network_stops_early() {
        let mut f = healthy();
        f.adapters.clear();
        assert_eq!(explain(&f).len(), 1);
    }
}
