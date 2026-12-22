//! Read-only user Flatpak inventory shared by the GUI and command line.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::package::flatpak::app_ref;
use crate::utils::process::{CommandSpec, run_capture, which};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledFlatpak {
    pub id: String,
    pub reference: String,
    pub name: String,
    pub version: String,
    pub origin: String,
}

pub fn user_flatpaks() -> Result<Option<Vec<InstalledFlatpak>>, String> {
    let Some(program) = which("flatpak") else {
        return Ok(None);
    };
    let cmd = CommandSpec::new(
        program,
        [
            "list",
            "--user",
            "--app",
            "--columns=ref,name,version,origin",
        ],
    );
    let output = run_capture(&cmd).map_err(|error| error.to_string())?;
    parse(checked_list_output(&output)?).map(Some)
}

pub(super) fn checked_list_output(output: &std::process::Output) -> Result<&[u8], String> {
    if !output.status.success() {
        return Err(format!("Flatpak list exited with {}", output.status));
    }
    // Flatpak can warn and skip a ref whose deployment could not be read.
    // Its exit status alone does not establish that the inventory is complete.
    if !output.stderr.is_empty() {
        return Err("Flatpak reported warnings while listing installed applications".into());
    }
    Ok(&output.stdout)
}

pub(super) fn normalized_ref(reference: &str) -> Result<String, String> {
    let reference = if reference.starts_with("app/") {
        reference.to_owned()
    } else {
        format!("app/{reference}")
    };
    app_ref(&reference).ok_or("Invalid installed Flatpak ref")?;
    Ok(reference)
}

fn parse(bytes: &[u8]) -> Result<Vec<InstalledFlatpak>, String> {
    let data = std::str::from_utf8(bytes).map_err(|_| "Invalid Flatpak inventory encoding")?;
    let mut apps = BTreeMap::new();
    for line in data.lines().filter(|line| !line.is_empty()) {
        let [reference, name, version, origin] = line
            .split('\t')
            .collect::<Vec<_>>()
            .as_slice()
            .try_into()
            .map_err(|_| "Unexpected Flatpak inventory columns")?;
        let reference = normalized_ref(reference)?;
        let (id, _, _) = app_ref(&reference).expect("normalized application ref");
        let app = InstalledFlatpak {
            id: id.into(),
            reference: reference.clone(),
            name: name.into(),
            version: version.into(),
            origin: origin.into(),
        };
        if let Some(previous) = apps.insert(reference, app.clone())
            && previous != app
        {
            return Err("Conflicting metadata for an installed Flatpak ref".into());
        }
    }
    Ok(apps.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_inventory_is_not_treated_as_empty_or_authoritative() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::{ExitStatus, Output};
        let mut output = Output {
            status: ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: b"Unable to load deployment details".to_vec(),
        };
        assert!(checked_list_output(&output).is_err());
        output.stderr.clear();
        output.status = ExitStatus::from_raw(1 << 8);
        assert!(checked_list_output(&output).is_err());
        output.status = ExitStatus::from_raw(0);
        assert!(checked_list_output(&output).unwrap().is_empty());
    }

    #[test]
    fn parse_user_application_inventory() {
        let data = b"org.example.Editor/x86_64/stable\tEditor\t1.2.3\tflathub\n";
        assert_eq!(parse(data).unwrap()[0].version, "1.2.3");
        assert!(parse(b"runtime/org.example.Editor/x86_64/stable\tEditor\t1\tflathub\n").is_err());
        assert!(parse(b"org.example.Editor\tEditor\n").is_err());
    }
}
