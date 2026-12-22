//! Addresses, networks and who is behind a proxy.

use super::url::without_port;
use crate::error::{Error, Result};
use std::net::IpAddr;

/// `10.0.0.0/8`, or a single address.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Network {
    address: IpAddr,
    prefix: u8,
}

impl Network {
    pub fn parse(text: &str) -> Option<Network> {
        let (address, prefix) = match text.trim().split_once('/') {
            Some((address, prefix)) => (address, Some(prefix.parse::<u8>().ok()?)),
            None => (text.trim(), None),
        };
        let address: IpAddr = address.trim_matches(['[', ']']).parse().ok()?;
        let longest = if address.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(longest);
        (prefix <= longest).then_some(Network { address, prefix })
    }

    pub fn contains(&self, address: IpAddr) -> bool {
        let same = |a: u128, b: u128, bits: u32| {
            let ignored = bits - u32::from(self.prefix);
            ignored == 128 || a >> ignored == b >> ignored
        };
        match (self.address, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => same(u32::from(network).into(), u32::from(address).into(), 32),
            (IpAddr::V6(network), IpAddr::V6(address)) => same(network.into(), address.into(), 128),
            _ => false,
        }
    }
}

/// The proxies whose `X-Forwarded-*` headers are believed.
#[derive(Debug, Clone)]
pub(crate) struct TrustedProxies(Vec<Network>);

impl TrustedProxies {
    /// Addresses and networks. `private` stands for all networks that aren't part of the internet.
    pub fn parse(networks: &[String]) -> Result<Self> {
        const PRIVATE: [&str; 8] =
            ["127.0.0.0/8", "::1", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "fc00::/7", "fe80::/10"];
        let parse = |network| {
            Network::parse(network)
                .ok_or_else(|| Error::Config(format!("server.trusted_proxies: {network:?} is not an address or a network")))
        };
        let networks = networks.iter().flat_map(|network| if network == "private" { PRIVATE.to_vec() } else { vec![network.as_str()] });
        networks.map(parse).collect::<Result<_>>().map(TrustedProxies)
    }

    pub fn trusts(&self, address: IpAddr) -> bool {
        self.0.iter().any(|network| network.contains(address))
    }

    /// Who a request comes from, given the address it was received from and the values of
    /// `X-Forwarded-For`. Every proxy adds the address it received the request from, so the
    /// client is the last one that isn't a proxy itself. What comes before could be made up.
    pub fn client<'a>(&self, peer: IpAddr, forwarded_for: impl Iterator<Item = &'a str>) -> IpAddr {
        if !self.trusts(peer) {
            return peer;
        }
        let chain: Vec<IpAddr> =
            forwarded_for.flat_map(|value| value.split(',')).filter_map(|a| without_port(a.trim()).parse().ok()).collect();
        let client = chain.iter().rev().find(|address| !self.trusts(**address)).or(chain.first());
        client.copied().unwrap_or(peer).to_canonical()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn networks() {
        let network = Network::parse("10.1.0.0/16").unwrap();
        assert!(network.contains(ip("10.1.200.3")) && network.contains(ip("::ffff:10.1.0.9")));
        assert!(!network.contains(ip("10.2.0.1")) && !network.contains(ip("::1")));
        assert!(Network::parse("0.0.0.0/0").unwrap().contains(ip("8.8.8.8")));
        assert!(Network::parse("::/0").unwrap().contains(ip("2001:db8::1")));
        assert!(Network::parse("fc00::/7").unwrap().contains(ip("fd12::1")));
        assert!(Network::parse("[::1]").unwrap().contains(ip("::1")));
        for wrong in ["", "10.0.0.0/33", "example.com", "10.0.0/8", "::1/129"] {
            assert_eq!(Network::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn clients_behind_proxies() {
        let proxies = TrustedProxies::parse(&["private".into()]).unwrap();
        let client = |peer: &str, header: &[&str]| proxies.client(ip(peer), header.iter().copied()).to_string();
        assert_eq!(client("203.0.113.9", &["1.2.3.4"]), "203.0.113.9", "not a proxy, so the header may be a lie");
        assert_eq!(client("127.0.0.1", &["1.2.3.4"]), "1.2.3.4");
        assert_eq!(client("10.0.0.1", &["6.6.6.6, 1.2.3.4, 10.0.0.2"]), "1.2.3.4", "the first one was made up");
        assert_eq!(client("10.0.0.1", &["6.6.6.6", "1.2.3.4:5678"]), "1.2.3.4");
        assert_eq!(client("10.0.0.1", &["10.0.0.7, 10.0.0.2"]), "10.0.0.7", "a client in the same network");
        assert_eq!(client("10.0.0.1", &["unknown", ""]), "10.0.0.1");
        assert_eq!(client("::ffff:127.0.0.1", &["[2001:db8::1]:80"]), "2001:db8::1");
        let cdn = TrustedProxies::parse(&["198.51.100.0/24".into()]).unwrap();
        assert_eq!(cdn.client(ip("198.51.100.7"), ["1.2.3.4"].into_iter()), ip("1.2.3.4"));
        assert_eq!(cdn.client(ip("127.0.0.1"), ["1.2.3.4"].into_iter()), ip("127.0.0.1"));
        assert!(TrustedProxies::parse(&["cloudflare".into()]).is_err());
        assert!(!TrustedProxies::parse(&[]).unwrap().trusts(ip("127.0.0.1")));
    }
}
