use url::Url;

use crate::config::AppEnv;

/// Whether a webhook URL may be called from this environment.
///
/// Production requires HTTPS and rejects loopback, link-local, and private addresses.
/// Hostnames are not resolved here.
#[must_use]
pub fn target_allowed(raw: &str, env: AppEnv) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("metadata.google.internal") {
        return false;
    }
    let ip = host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .ok();
    match (env, url.scheme()) {
        (AppEnv::Production | AppEnv::Demo, "https") => {
            !host.eq_ignore_ascii_case("localhost") && ip.is_none_or(public_ip)
        }
        (AppEnv::Production | AppEnv::Demo, _) => false,
        (_, "https") => true,
        (_, "http") => {
            host.eq_ignore_ascii_case("localhost") || ip.is_some_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

pub(super) fn public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            let [first, second, third, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    (first, second, third),
                    (0 | 224..=255, _, _) | (100, 64..=127, _) | (192, 0, 0) | (198, 18 | 19, _)
                )
        }
        std::net::IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_ip(mapped.into());
            }
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && segments[0] != 0x2002
                && segments[..2] != [0x2001, 0xdb8]
                && segments[..2] != [0x2001, 0]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_rejects_local_and_plaintext() {
        assert!(target_allowed(
            "https://merchant.example/hook",
            AppEnv::Production
        ));
        assert!(!target_allowed(
            "http://merchant.example/hook",
            AppEnv::Production
        ));
        assert!(!target_allowed(
            "https://127.0.0.1/hook",
            AppEnv::Production
        ));
        assert!(!target_allowed(
            "https://user:pass@merchant.example/hook",
            AppEnv::Production
        ));
        assert!(!target_allowed(
            "https://[::ffff:127.0.0.1]/hook",
            AppEnv::Production
        ));
        assert!(!target_allowed(
            "https://100.100.100.200/hook",
            AppEnv::Production
        ));
        assert!(target_allowed(
            "http://127.0.0.1:9/hook",
            AppEnv::Development
        ));
        assert!(!target_allowed(
            "http://merchant.example/hook",
            AppEnv::Development
        ));
    }
}
