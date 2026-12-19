use crate::{Result, USAGE};
use psynive_core::Cancel;

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    if args.next().as_deref() != Some("add") {
        return Err(USAGE.into());
    }
    let mut home = None;
    let mut id = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .filter(|value| !value.is_empty() && !value.starts_with("--"))
            .ok_or(USAGE)?;
        match arg.as_str() {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--backgrounds" if path.is_none() => path = Some(value),
            _ => return Err(USAGE.into()),
        }
    }

    let id = id.ok_or(USAGE)?;
    let path = path.ok_or(USAGE)?;
    let target = crate::Target::resolve(home, Some(id))?;
    let persona = target.open()?;
    let docs = crate::create::backgrounds(&path)?;
    persona.operate(|sdk| sdk.record_backgrounds(&docs, &Cancel::new()))?;
    let counts = crate::create::background_counts(&docs);
    Ok(format!(
        "Recorded: {counts}. Backgrounds already present are not saved twice."
    ))
}

#[cfg(test)]
#[path = "../tests/background.rs"]
mod tests;
