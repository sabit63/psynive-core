use crate::{Result, USAGE};
use psynive_core::Cancel;

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let mut home = None;
    let mut id = None;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or(USAGE)
        };
        match arg.as_str() {
            "--home" if home.is_none() => home = Some(value()?),
            "--persona" if id.is_none() => id = Some(value()?),
            _ => return Err(USAGE.into()),
        }
    }
    let target = crate::Target::resolve(home, id)?;
    let persona = target.open()?;
    let removed = persona.operate(|sdk| sdk.finish_all_forgetting(&Cancel::new()))?;
    Ok(format!(
        "Removed {removed} forgotten original texts left by interrupted forgets."
    ))
}

#[cfg(test)]
#[path = "../tests/forgetting.rs"]
mod tests;
