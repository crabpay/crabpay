use url::Url;

/// Longest accepted browser redirect.
pub const MAX_REDIRECT_LEN: usize = 2048;

/// Checks a buyer redirect URL.
///
/// HTTPS is required except for `localhost`, `127.0.0.1`, and `::1`, which may
/// use HTTP so local checkout can run without a certificate. Credentials in
/// the URL are rejected. The returned string is the trimmed input, not a
/// re-serialized URL.
///
/// # Errors
///
/// Returns an error when the URL is too long, not absolute HTTP(S), points at
/// a non-local HTTP host, or embeds a username or password.
pub fn validate_success_url(input: &str) -> Result<String, RedirectError> {
    let input = input.trim();
    if input.is_empty() || input.len() > MAX_REDIRECT_LEN {
        return Err(RedirectError::Invalid);
    }
    let url = Url::parse(input).map_err(|_| RedirectError::Invalid)?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err(RedirectError::Scheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RedirectError::Credentials);
    }
    let host = url.host_str().ok_or(RedirectError::Invalid)?;
    if url.scheme() == "http" && !is_loopback(host) {
        return Err(RedirectError::Insecure);
    }
    Ok(input.to_owned())
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Why a redirect URL was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RedirectError {
    #[error("redirect URL must be an absolute http(s) URL")]
    Invalid,
    #[error("redirect URL scheme is not allowed")]
    Scheme,
    #[error("redirect URL may use http only for localhost")]
    Insecure,
    #[error("redirect URL must not contain credentials")]
    Credentials,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_https_and_local_http() {
        assert!(validate_success_url("https://merchant.example/orders/10027").is_ok());
        assert!(validate_success_url("http://127.0.0.1:3000/done").is_ok());
        assert!(validate_success_url("http://localhost/done").is_ok());
    }

    #[test]
    fn rejects_insecure_remote_and_credentials() {
        assert_eq!(
            validate_success_url("http://merchant.example/done"),
            Err(RedirectError::Insecure)
        );
        assert_eq!(
            validate_success_url("javascript:alert(1)"),
            Err(RedirectError::Scheme)
        );
        assert_eq!(
            validate_success_url("https://user:pass@merchant.example/done"),
            Err(RedirectError::Credentials)
        );
    }
}
