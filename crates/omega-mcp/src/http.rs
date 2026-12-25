//! Streamable HTTP with explicit, operator-selected authorization endpoints.
use crate::{
    Mcp, Progress,
    config::{ClientCredentials, Endpoint},
};
use reqwest::{Url, redirect};
use rmcp::{
    ServiceExt,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    net::IpAddr,
    path::Path,
    time::{Duration, SystemTime},
};
use tokio::time::timeout;

fn endpoint(raw: &str, allow_http: bool) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "invalid MCP URL")?;
    let local = url
        .host_str()
        .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    if url.host().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (allow_http && local && url.scheme() == "http"))
    {
        return Err(
            "MCP requires HTTPS without userinfo, query or fragment (HTTP only on a loopback IP)"
                .into(),
        );
    }
    Ok(url)
}

fn check_variable(name: &str) -> Result<(), String> {
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err("invalid MCP credential variable".into());
    }
    Ok(())
}

pub(super) fn validate(
    url: &str,
    bearer: Option<&str>,
    oauth: Option<&ClientCredentials>,
) -> Result<(), String> {
    let resource = endpoint(url, true)?;
    match (bearer, oauth) {
        (Some(_), Some(_)) => return Err("choose one MCP credential source".into()),
        (Some(name), None) => check_variable(name)?,
        (None, Some(grant)) => {
            endpoint(&grant.token_url, resource.scheme() == "http")?;
            check_variable(&grant.client_secret_env)?;
            if grant.client_id.trim().is_empty()
                || grant.scopes.iter().any(|scope| {
                    scope.is_empty()
                        || !scope
                            .bytes()
                            .all(|c| c.is_ascii_graphic() && c != b'"' && c != b'\\')
                })
            {
                return Err("invalid MCP OAuth client ID or scopes".into());
            }
        }
        (None, None) => {}
    }
    Ok(())
}

fn secret(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty() && !s.contains(['\r', '\n']))
        .ok_or_else(|| "missing or invalid MCP credential".into())
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: String,
}

fn encode_form(value: &str, output: &mut String) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push(char::from(b"0123456789ABCDEF"[(byte >> 4) as usize]));
            output.push(char::from(b"0123456789ABCDEF"[(byte & 0x0f) as usize]));
        }
    }
}

// Pin the token endpoint from trusted configuration. Never let an MCP server
// supply the URL that receives the operator's client secret. This intentionally
// implements only MCP's client_secret_post grant, which is the grant exposed by
// this adapter's configuration and avoids pulling an OAuth client stack into
// every MCP build.
async fn exchange(
    http: &reqwest::Client,
    url: &str,
    grant: &ClientCredentials,
) -> Result<String, String> {
    let failed = "MCP OAuth token exchange failed";
    let client_secret = secret(&grant.client_secret_env)?;
    let mut form = String::new();
    for (name, value) in [
        ("grant_type", "client_credentials"),
        ("client_id", grant.client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("resource", url),
    ] {
        if !form.is_empty() {
            form.push('&');
        }
        encode_form(name, &mut form);
        form.push('=');
        encode_form(value, &mut form);
    }
    if !grant.scopes.is_empty() {
        form.push_str("&scope=");
        encode_form(&grant.scopes.join(" "), &mut form);
    }
    let response = http
        .post(&grant.token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form)
        .send()
        .await
        .map_err(|_| failed)?;
    if !response.status().is_success()
        || response.content_length().is_some_and(|size| size > 65_536)
    {
        return Err(failed.into());
    }
    let body = response.bytes().await.map_err(|_| failed)?;
    if body.len() > 65_536 {
        return Err(failed.into());
    }
    let token = serde_json::from_slice::<TokenResponse>(&body)
        .map_err(|_| failed)?
        .access_token;
    if token.is_empty() || token.contains(['\r', '\n']) {
        return Err(failed.into());
    }
    Ok(token)
}

pub(super) fn file_token(path: &Path, resource: &str) -> Result<(String, [u8; 32]), String> {
    let failed = "invalid or expired MCP token file";
    let entry = std::fs::symlink_metadata(path).map_err(|_| failed)?;
    if !entry.is_file() {
        return Err(failed.into());
    }
    let file = std::fs::File::open(path).map_err(|_| failed)?;
    let md = file.metadata().map_err(|_| failed)?;
    if !md.is_file() || md.len() > 65536 {
        return Err(failed.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if md.mode() & 0o077 != 0 || (md.dev(), md.ino()) != (entry.dev(), entry.ino()) {
            return Err(failed.into());
        }
    }
    let mut raw = Vec::new();
    file.take(65537).read_to_end(&mut raw).map_err(|_| failed)?;
    if raw.len() > 65536 {
        return Err(failed.into());
    }
    let fields: serde_json::Value = serde_json::from_slice(&raw).map_err(|_| failed)?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| failed)?
        .as_secs();
    if fields["resource"] != resource
        || fields["expires_at"].as_u64().unwrap_or_default() <= now + 5
    {
        return Err(failed.into());
    }
    let value = fields["access_token"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(failed)?;
    Ok((value.to_owned(), Sha256::digest(&raw).into()))
}

pub(super) async fn connect(
    endpoint: &Endpoint,
    url: &str,
    bearer: Option<&str>,
    file: Option<&Path>,
    oauth: Option<&ClientCredentials>,
    limit: Duration,
) -> Result<Mcp, String> {
    let http = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(limit)
        .build()
        .map_err(|_| "cannot initialize MCP HTTP client")?;
    let mut options = StreamableHttpClientTransportConfig::with_uri(url.to_owned())
        .reinit_on_expired_session(false);
    // Tool calls can have irreversible effects. A lost session or a rejected
    // credential must never trigger a transparent tools/call replay.
    let mut stamp = None;
    options.auth_header = match (bearer, oauth, file) {
        (Some(name), None, None) => Some(secret(name)?),
        (None, Some(grant), None) => Some(
            timeout(limit, exchange(&http, url, grant))
                .await
                .map_err(|_| "MCP OAuth timeout")??,
        ),
        (None, None, Some(path)) => {
            let (token, digest) = file_token(path, url)?;
            stamp = Some(digest);
            Some(token)
        }
        (None, None, None) => None,
        _ => return Err("choose one MCP credential source".into()),
    };
    let transport = StreamableHttpClientTransport::with_client(http, options);
    let client = timeout(limit, Progress::default().serve(transport))
        .await
        .map_err(|_| "MCP initialization timeout")?
        .map_err(|_| "MCP HTTP initialization failed")?;
    let identity = if let Some(path) = file {
        serde_json::to_vec(&("streamable-http-token-file-v1", url, path))
    } else {
        serde_json::to_vec(&("streamable-http-v1", url, bearer, oauth))
    }
    .map_err(|_| "invalid MCP identity")?;
    let mut mcp = Mcp::discover(
        endpoint,
        client,
        limit,
        hex::encode(Sha256::digest(&identity)),
        |tool| {
            let definition = serde_json::to_vec(tool).map_err(|_| "invalid MCP definition")?;
            Ok(hex::encode(
                Sha256::new()
                    .chain_update(&identity)
                    .chain_update(definition)
                    .finalize(),
            ))
        },
    )
    .await?;
    mcp.stamp = stamp;
    Ok(mcp)
}

#[cfg(test)]
mod tests {
    use super::encode_form;

    #[test]
    fn encodes_oauth_form_values_without_delimiter_injection() {
        let mut encoded = String::new();
        encode_form("client id/+?", &mut encoded);
        assert_eq!(encoded, "client%20id%2F%2B%3F");
    }
}
