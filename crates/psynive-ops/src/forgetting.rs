use crate::Result;
use psynive_core::Cancel;

#[cfg(test)]
pub(super) fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("finish-forgetting", args)?)
}

pub(super) fn run(matches: &clap::ArgMatches) -> Result<String> {
    let target = crate::Target::from_args(matches)?;
    let persona = target.open()?;
    let removed = persona.operate(|sdk| sdk.finish_all_forgetting(&Cancel::new()))?;
    Ok(format!(
        "Removed {removed} forgotten original texts left by interrupted forgets."
    ))
}

#[cfg(test)]
#[path = "../tests/forgetting.rs"]
mod tests;
