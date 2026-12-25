// Reads and fixes the Windows Firewall rule for this app only. It never turns the firewall off.
use crate::{DISCOVERY_PORT, TCP_PORTS};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface, Result};

pub const PRIVATE: i32 = 2;
const NAMES: [&str; 2] = ["Deskbridge (connection)", "Deskbridge (find computers)"];
const TCP: i32 = 6;
const UDP: i32 = 17;
const ANY_PROTOCOL: i32 = 256;

#[derive(Clone, Debug)]
pub struct Rule {
    pub app: String,
    pub enabled: bool,
    pub inbound: bool,
    pub allow: bool,
    pub profiles: i32,
    pub protocol: i32,
    pub ports: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Allowed,
    Blocked,
    NoRule,
}

fn covers(ports: &str, port: u16) -> bool {
    let ports = ports.trim();
    ports.is_empty() || ports == "*" || ports.split(',').any(|p| {
        let (a, b) = p.split_once('-').unwrap_or((p, p));
        matches!((a.trim().parse::<u16>(), b.trim().parse::<u16>()), (Ok(a), Ok(b)) if (a..=b).contains(&port))
    })
}

// In Windows a matching "block" rule always beats an "allow" rule.
pub fn verdict(rules: &[Rule], exe: &str, profiles: i32, protocol: i32, port: u16) -> Verdict {
    let mut result = Verdict::NoRule;
    for r in rules {
        if r.enabled && r.inbound && r.app.eq_ignore_ascii_case(exe) && r.profiles & profiles == profiles
            && (r.protocol == protocol || r.protocol == ANY_PROTOCOL) && covers(&r.ports, port)
        {
            if !r.allow {
                return Verdict::Blocked;
            }
            result = Verdict::Allowed;
        }
    }
    result
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub on: bool,
    pub block_everything: bool,
    pub now: Verdict,
    pub on_private: Verdict,
}

fn exe_path() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn policy() -> Result<INetFwPolicy2> {
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_ALL) }
}

fn our_rules(policy: &INetFwPolicy2) -> Result<Vec<(INetFwRule, Rule)>> {
    let exe = exe_path();
    rules_where(policy, |_, app| app.eq_ignore_ascii_case(&exe))
}

fn rules_where(policy: &INetFwPolicy2, wanted: impl Fn(&INetFwRule, &str) -> bool) -> Result<Vec<(INetFwRule, Rule)>> {
    let mut found = Vec::new();
    unsafe {
        let list: IEnumVARIANT = policy.Rules()?._NewEnum()?.cast()?;
        loop {
            let (mut item, mut n) = ([VARIANT::default()], 0u32);
            if list.Next(&mut item, &mut n).is_err() || n == 0 {
                break;
            }
            let Ok(rule) = IDispatch::try_from(&item[0]).and_then(|u| u.cast::<INetFwRule>()) else { continue };
            let app = rule.ApplicationName().map(|a| String::from_utf16_lossy(&a)).unwrap_or_default();
            if !wanted(&rule, &app) {
                continue;
            }
            let info = describe(&rule)?;
            found.push((rule, info));
        }
    }
    Ok(found)
}

fn both(rules: &[Rule], profiles: i32) -> Verdict {
    let exe = exe_path();
    let tcp = verdict(rules, &exe, profiles, TCP, TCP_PORTS[0]);
    let udp = verdict(rules, &exe, profiles, UDP, DISCOVERY_PORT);
    match (tcp, udp) {
        (Verdict::Blocked, _) | (_, Verdict::Blocked) => Verdict::Blocked,
        (Verdict::Allowed, Verdict::Allowed) => Verdict::Allowed,
        _ => Verdict::NoRule,
    }
}

pub fn read() -> Result<Facts> {
    let policy = policy()?;
    let rules: Vec<Rule> = our_rules(&policy)?.into_iter().map(|(_, r)| r).collect();
    unsafe {
        let current = policy.CurrentProfileTypes()?;
        let (mut on, mut block) = (false, false);
        for bit in [1, 2, 4] {
            if current & bit != 0 {
                on |= policy.get_FirewallEnabled(NET_FW_PROFILE_TYPE2(bit))? == VARIANT_TRUE;
                block |= policy.get_BlockAllInboundTraffic(NET_FW_PROFILE_TYPE2(bit))? == VARIANT_TRUE;
            }
        }
        Ok(Facts { on, block_everything: on && block, now: both(&rules, current), on_private: both(&rules, PRIVATE) })
    }
}

// Only describes the rule. Nothing changes in Windows until it is added.
fn new_rule(name: &str, exe: &str, protocol: i32, ports: &str) -> Result<INetFwRule> {
    unsafe {
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_ALL)?;
        rule.SetName(&BSTR::from(name))?;
        rule.SetDescription(&BSTR::from("Lets your paired computer reach Deskbridge on private networks."))?;
        rule.SetGrouping(&BSTR::from("Deskbridge"))?;
        rule.SetApplicationName(&BSTR::from(exe))?;
        rule.SetProtocol(protocol)?;
        rule.SetLocalPorts(&BSTR::from(ports))?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetProfiles(PRIVATE)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        Ok(rule)
    }
}

fn describe(rule: &INetFwRule) -> Result<Rule> {
    unsafe {
        Ok(Rule {
            app: rule.ApplicationName().map(|a| String::from_utf16_lossy(&a)).unwrap_or_default(),
            enabled: rule.Enabled()? == VARIANT_TRUE,
            inbound: rule.Direction()? == NET_FW_RULE_DIR_IN,
            allow: rule.Action()? == NET_FW_ACTION_ALLOW,
            profiles: rule.Profiles()?,
            protocol: rule.Protocol()?,
            ports: rule.LocalPorts().map(|p| String::from_utf16_lossy(&p)).unwrap_or_default(),
        })
    }
}

// Needs administrator rights, so only the elevated helper calls it.
pub fn allow_on_private() -> Result<()> {
    let policy = policy()?;
    let existing = our_rules(&policy)?;
    let rules: Vec<Rule> = existing.iter().map(|(_, r)| r.clone()).collect();
    unsafe {
        // Pressing Cancel on Windows' own firewall question leaves hidden block rules. Switch ours off.
        for (rule, info) in &existing {
            if info.enabled && info.inbound && !info.allow {
                rule.SetEnabled(VARIANT_FALSE)?;
            }
        }
        let exe = exe_path();
        let tcp = format!("{}-{}", TCP_PORTS[0], TCP_PORTS[TCP_PORTS.len() - 1]);
        for (name, protocol, port, ports) in [
            (NAMES[0], TCP, TCP_PORTS[0], tcp),
            (NAMES[1], UDP, DISCOVERY_PORT, DISCOVERY_PORT.to_string()),
        ] {
            let allowed: Vec<Rule> = rules.iter().filter(|r| r.allow).cloned().collect();
            if verdict(&allowed, &exe, PRIVATE, protocol, port) == Verdict::Allowed {
                continue;
            }
            policy.Rules()?.Add(&new_rule(name, &exe, protocol, &ports)?)?;
        }
    }
    // Permissions for places Deskbridge no longer runs from.
    let _ = remove_ours(false);
    Ok(())
}

// Removes only rules this app made itself: its own two names, for a file called Deskbridge.exe.
// Windows deletes by name, so each rule first gets a name nobody else has.
pub fn remove_ours(here_too: bool) -> Result<()> {
    let (policy, here) = (policy()?, exe_path());
    let ours = rules_where(&policy, |rule, app| {
        let name = unsafe { rule.Name() }.map(|n| String::from_utf16_lossy(&n)).unwrap_or_default();
        made_by_us(&name, app) && (here_too || !app.eq_ignore_ascii_case(&here))
    })?;
    for (n, (rule, _)) in ours.iter().enumerate() {
        let name = BSTR::from(format!("Deskbridge (removing {n} {})", std::process::id()));
        unsafe {
            rule.SetName(&name)?;
            policy.Rules()?.Remove(&name)?;
        }
    }
    Ok(())
}

fn made_by_us(name: &str, app: &str) -> bool {
    NAMES.contains(&name) && app.to_lowercase().ends_with("\\deskbridge.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(allow: bool, profiles: i32, ports: &str) -> Rule {
        Rule { app: "C:\\Apps\\Deskbridge.exe".into(), enabled: true, inbound: true, allow, profiles, protocol: TCP, ports: ports.into() }
    }
    fn check(rules: &[Rule], profiles: i32) -> Verdict {
        verdict(rules, "c:\\apps\\deskbridge.exe", profiles, TCP, 47811)
    }

    #[test]
    fn private_rule_does_not_open_public_networks() {
        let rules = [rule(true, PRIVATE, "47811-47813")];
        assert_eq!(check(&rules, 2), Verdict::Allowed);
        assert_eq!(check(&rules, 4), Verdict::NoRule);
    }

    // Asks Windows to build our rule and reads it back, without adding it.
    #[test]
    fn windows_accepts_our_rule_and_it_is_private_only() {
        let _com = crate::net::Com::start();
        let exe = "C:\\Apps\\Deskbridge.exe";
        let made = describe(&new_rule("test", exe, TCP, "47811-47813").unwrap()).unwrap();
        assert_eq!(made.profiles, PRIVATE);
        assert_eq!(check(&[made.clone()], PRIVATE), Verdict::Allowed);
        assert_eq!(check(&[made], 4), Verdict::NoRule);
    }

    // Every Windows has many rules. Finding none means that reading is broken, not that there are none.
    #[test]
    fn the_real_rules_can_be_read() {
        let _com = crate::net::Com::start();
        let all = rules_where(&policy().unwrap(), |_, _| true).unwrap();
        assert!(all.len() > 20, "found {}", all.len());
    }

    #[test]
    fn only_our_own_rules_are_removed() {
        assert!(made_by_us("Deskbridge (connection)", "D:\\Old\\deskbridge.exe"));
        assert!(!made_by_us("deskbridge.exe", "D:\\Old\\deskbridge.exe"));
        assert!(!made_by_us("Deskbridge (connection)", "D:\\Other.exe"));
    }

    #[test]
    fn a_block_rule_wins() {
        assert_eq!(check(&[rule(true, 2, "*"), rule(false, 2, "*")], 2), Verdict::Blocked);
    }

    #[test]
    fn other_programs_ports_and_disabled_rules_do_not_count() {
        assert_eq!(check(&[rule(true, 2, "80,443")], 2), Verdict::NoRule);
        let mut off = rule(true, 2, "*");
        off.enabled = false;
        assert_eq!(check(&[off], 2), Verdict::NoRule);
        let mut moved = rule(true, 2, "*");
        moved.app = "D:\\Deskbridge.exe".into();
        assert_eq!(check(&[moved], 2), Verdict::NoRule);
    }
}
