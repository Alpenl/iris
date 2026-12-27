//! A bounded data-only .cube profile. Only this validated type can construct the
//! fixed preview filter; shader code/filter strings are never accepted from a guest.
use super::{
    files::Artifact,
    ledger::{Ledger, Resource},
};
use iris_api::v2::ErrorCode;
use iris_base::net::http_client::HttpCancel;
use std::sync::Arc;
pub(crate) struct MonitorLut {
    artifact: Arc<Artifact>,
}
impl MonitorLut {
    /// Background-only file validation, bound to an already authorized artifact.
    pub(crate) fn prepare(
        artifact: Arc<Artifact>,
        ledger: &Ledger,
        cancel: &HttpCancel,
    ) -> Result<Arc<Self>, ErrorCode> {
        if artifact.format != "cube" || artifact.size() > 4 << 20 {
            return Err(ErrorCode::Unsupported);
        }
        let _scratch = ledger.reserve(artifact.owner(), &[(Resource::HostBytes, 8 << 20)])?;
        let mut bytes = vec![0; artifact.size() as usize];
        let mut offset = 0;
        while offset < bytes.len() {
            let n = artifact.read_at(offset as u64, &mut bytes[offset..], cancel)?;
            if n == 0 {
                return Err(ErrorCode::IoError);
            }
            offset += n;
        }
        validate(&bytes)?;
        Ok(Arc::new(Self { artifact }))
    }
    pub(crate) fn filter(&self) -> Result<String, ErrorCode> {
        let path = self.artifact.path();
        let path = path.to_str().ok_or(ErrorCode::Unsupported)?;
        // `path` stays `&str` on every target so the same call passes clippy on each.
        #[cfg(windows)]
        let owned = {
            let stripped = path
                .strip_prefix(r"\\?\")
                .filter(|s| !s.starts_with("UNC\\") && s.len() < 240)
                .unwrap_or(path);
            stripped.replace('\\', "/")
        };
        #[cfg(windows)]
        let path = owned.as_str();
        let option = escape(path, ":\\'");
        let graph = format!(
            "lut3d=file={}:interp=trilinear",
            escape(&option, "[]=;,\\'")
        );
        // mpv's length-delimited graph value encloses the entire generated
        // libavfilter graph, including commas or brackets in a host temp path.
        Ok(format!(
            "@iris-monitor-lut:lavfi=graph=%{}%{}",
            graph.len(),
            graph
        ))
    }
}

impl iris_core::player::MonitorLutFilter for MonitorLut {
    fn filter_spec(&self) -> anyhow::Result<String> {
        self.filter()
            .map_err(|e| anyhow::anyhow!("invalid LUT preview: {e:?}"))
    }
}
fn escape(value: &str, special: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if special.contains(ch) || ch.is_ascii_whitespace() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
fn parse_sample(s: &str) -> Result<f32, ErrorCode> {
    let val: f32 = s.parse().map_err(|_| ErrorCode::InvalidArgument)?;
    if !val.is_finite() || !(-16. ..=16.).contains(&val) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(val)
}
fn triple(a: &str, b: &str, c: &str) -> Result<[f32; 3], ErrorCode> {
    Ok([parse_sample(a)?, parse_sample(b)?, parse_sample(c)?])
}
fn validate(bytes: &[u8]) -> Result<u32, ErrorCode> {
    if bytes.contains(&0) {
        return Err(ErrorCode::InvalidArgument);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    let mut size = None::<u32>;
    let mut min = None;
    let mut max = None;
    let mut rows = 0usize;
    let mut title = false;
    for line in text.lines() {
        if line.len() > 512 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_ascii_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        match first {
            "TITLE" if !title && rows == 0 => {
                title = true;
                let trimmed = line[5..].trim_start();
                if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            "LUT_3D_SIZE" if size.is_none() && rows == 0 => {
                let (Some(n_str), None) = (parts.next(), parts.next()) else {
                    return Err(ErrorCode::Unsupported);
                };
                let n = n_str
                    .parse::<u32>()
                    .map_err(|_| ErrorCode::InvalidArgument)?;
                if !(2..=65).contains(&n) {
                    return Err(ErrorCode::QuotaExceeded);
                }
                size = Some(n);
            }
            "DOMAIN_MIN" if min.is_none() && rows == 0 => {
                let (Some(a), Some(b), Some(c), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return Err(ErrorCode::InvalidArgument);
                };
                min = Some(triple(a, b, c)?);
            }
            "DOMAIN_MAX" if max.is_none() && rows == 0 => {
                let (Some(a), Some(b), Some(c), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return Err(ErrorCode::InvalidArgument);
                };
                max = Some(triple(a, b, c)?);
            }
            _ => {
                if size.is_none() {
                    return Err(ErrorCode::Unsupported);
                }
                let (Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next()) else {
                    return Err(ErrorCode::InvalidArgument);
                };
                triple(first, b, c)?;
                rows += 1;
                if rows > 65usize.pow(3) {
                    return Err(ErrorCode::QuotaExceeded);
                }
            }
        }
    }
    let size = size.ok_or(ErrorCode::Unsupported)?;
    let min = min.unwrap_or([0.; 3]);
    let max = max.unwrap_or([1.; 3]);
    if rows != (size as usize).pow(3)
        || min
            .into_iter()
            .zip(max)
            .any(|(a, b)| !(b - a).is_finite() || b - a < 1e-4)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cube_rejects_unknown_directives_bad_dimensions_and_nonfinite_samples() {
        let cube = format!("TITLE \"preview\"\nLUT_3D_SIZE 2\n{}", "0 1 0\n".repeat(8));
        assert_eq!(validate(cube.as_bytes()), Ok(2));
        let empty_title = format!("TITLE \"\"\nLUT_3D_SIZE 2\n{}", "0 1 0\n".repeat(8));
        assert_eq!(validate(empty_title.as_bytes()), Ok(2));
        for value in [
            cube.replace("0 1 0", "nan 1 0"),
            cube.replace("SIZE 2", "SIZE 65"),
            cube.replace("TITLE", "INCLUDE"),
            cube.replace("TITLE \"preview\"", "TITLE \""),
            cube.replace("TITLE \"preview\"", "TITLE    \""),
            cube.replace("TITLE \"preview\"", "TITLE \"unclosed"),
            format!("{cube}0 0 0\n"),
        ] {
            assert!(validate(value.as_bytes()).is_err(), "must reject:\n{value}");
        }
        assert_eq!(escape("a':b\\c", ":\\'"), "a\\'\\:b\\\\c");
    }
}
