//! `src/instance.ts`
use tb_js::string::trim;
use tb_js::{Res, bail, re};

pub fn normalize_instance_name(instance_name: Option<&str>) -> Res<String> {
    let Some(name) = instance_name else { return Ok("default".to_owned()) };
    let normalized = trim(name);
    if !re!("^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").test(normalized) {
        bail!("Invalid instance name");
    }
    Ok(normalized.to_owned())
}
