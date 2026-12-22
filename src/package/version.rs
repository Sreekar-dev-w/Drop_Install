//! Read-only installed-package matching and version classification.
//!
//! A failed query is not evidence that a package is absent. Native matching
//! uses the package database, not filenames, descriptions, or desktop entries.

use std::cmp::Ordering;
use std::process::Output;

use thiserror::Error;

use super::{Inspection, PackageFormat, PackageMetadata};
use crate::system::package_manager::PackageManager;
use crate::utils::process::{CommandSpec, ProcessError, run_capture};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionRelation {
    New,
    Upgrade,
    Same,
    Downgrade,
    Unknown,
}

impl VersionRelation {
    /// Text that communicates the result without relying on badge color.
    pub fn badge(self) -> &'static str {
        match self {
            Self::New => "New installation",
            Self::Upgrade => "Upgrade available",
            Self::Same => "Same version (reinstall)",
            Self::Downgrade => "Downgrade",
            Self::Unknown => "Installed version or match unknown",
        }
    }

    /// Only a confirmed upgrade qualifies for automatic replacement.
    pub fn allows_automatic_replacement(self) -> bool {
        self == Self::Upgrade
    }
}

impl From<Ordering> for VersionRelation {
    fn from(ordering: Ordering) -> Self {
        match ordering {
            Ordering::Less => Self::Downgrade,
            Ordering::Equal => Self::Same,
            Ordering::Greater => Self::Upgrade,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMatch {
    pub relation: VersionRelation,
    pub installed_version: Option<String>,
}

impl VersionMatch {
    fn without_version(relation: VersionRelation) -> Self {
        Self {
            relation,
            installed_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledNativePackage {
    pub name: String,
    pub version: String,
    pub architecture: Option<String>,
}

#[derive(Debug, Error)]
pub enum NativeQueryError {
    #[error(transparent)]
    Run(#[from] ProcessError),
    #[error("{0} did not complete cleanly")]
    Failed(&'static str),
    #[error("{0} returned unexpected package information")]
    UnexpectedOutput(&'static str),
}

type Runner<'a> = dyn FnMut(&CommandSpec) -> Result<Output, ProcessError> + 'a;

/// Query the installed database and compare using the native version rules.
/// Callers must separately check distribution and architecture compatibility.
pub fn classify_native(inspection: &Inspection) -> VersionMatch {
    classify_native_with(inspection, &mut run_capture)
}

/// Injectable command runner for offline tests. Commands are unprivileged and
/// never use a shell. `Unknown` means never offer an automatic replacement.
pub fn classify_native_with(inspection: &Inspection, run: &mut Runner<'_>) -> VersionMatch {
    classify_metadata_with(
        inspection.format,
        &inspection.metadata,
        &inspection.path,
        run,
    )
}

fn classify_metadata_with(
    format: PackageFormat,
    metadata: &PackageMetadata,
    path: &std::path::Path,
    run: &mut Runner<'_>,
) -> VersionMatch {
    let unknown = VersionMatch::without_version(VersionRelation::Unknown);
    let Some(name) = metadata.name.as_deref().filter(|name| valid_identity(name)) else {
        return unknown;
    };
    let Some(version) = metadata
        .version
        .as_deref()
        .filter(|version| valid_version(version))
    else {
        return unknown;
    };
    let architecture = metadata
        .architecture
        .as_deref()
        .filter(|arch| valid_identity(arch));

    let (incoming, rows) = match format {
        PackageFormat::Arch if valid_arch_version(version) => (
            version.to_owned(),
            read_rows(run, "pacman", &["-Q"], parse_pacman),
        ),
        PackageFormat::Deb if architecture.is_some() && valid_deb_version(version) => (
            version.to_owned(),
            read_rows(run, "dpkg-query", &["-W", DEB_QUERY_FORMAT], parse_deb),
        ),
        PackageFormat::Rpm if architecture.is_some() => {
            // The inspector's display version can omit the epoch. Read the
            // exact EVR from the incoming file using the same query format as
            // the installed database. We require the query identity to agree
            // with the independently inspected metadata.
            let Some(incoming) = rpm_file_version(run, path, name, architecture, version) else {
                return unknown;
            };
            (
                incoming,
                read_rows(run, "rpm", &["-qa", "--qf", RPM_QUERY_FORMAT], parse_rpm),
            )
        }
        _ => return unknown,
    };
    let Ok(rows) = rows else { return unknown };
    let mut same_name = rows.iter().filter(|row| row.name == name);
    let mut exact = same_name.clone().filter(|row| {
        // Pacman's local database is keyed by exact package name, not arch.
        format == PackageFormat::Arch || row.architecture.as_deref() == architecture
    });
    let Some(installed) = exact.next() else {
        return if same_name.next().is_some() {
            // An architecture transition might replace an installed package.
            // Do not call it a fresh install without knowing the manager's plan.
            unknown
        } else {
            VersionMatch::without_version(VersionRelation::New)
        };
    };
    let universal = match format {
        PackageFormat::Deb => Some("all"),
        PackageFormat::Rpm => Some("noarch"),
        _ => None,
    };
    if exact.next().is_some()
        || universal.is_some_and(|universal| {
            same_name.any(|row| {
                row.architecture.as_deref() != architecture
                    && (architecture == Some(universal)
                        || row.architecture.as_deref() == Some(universal))
            })
        })
    {
        // An arch-independent package can replace an arch-specific one (or
        // vice versa). An exact row is not enough to disambiguate that plan.
        return unknown;
    }
    let Some(installed_version) = installed.version.as_deref() else {
        return unknown;
    };
    VersionMatch {
        relation: compare_native(format, &incoming, installed_version, run)
            .map_or(VersionRelation::Unknown, VersionRelation::from),
        installed_version: Some(installed_version.to_owned()),
    }
}

/// Compare dotted, decimal versions only. Empty components, prefixes,
/// suffixes, and whitespace are not part of this deliberately small grammar.
/// Components may be arbitrarily large; trailing zero components are equal.
/// The caller is responsible for proving both versions describe the same app.
pub fn compare_portable_versions(incoming: &str, installed: &str) -> Option<Ordering> {
    let numeric = |version: &str| {
        version.split('.').all(|component| {
            !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
        })
    };
    if !numeric(incoming) || !numeric(installed) {
        return None;
    }
    let (mut incoming_parts, mut installed_parts) = (incoming.split('.'), installed.split('.'));
    loop {
        let (a, b) = match (incoming_parts.next(), installed_parts.next()) {
            (None, None) => return Some(Ordering::Equal),
            (a, b) => (a.unwrap_or("0"), b.unwrap_or("0")),
        };
        let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
        let ordering = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        if ordering != Ordering::Equal {
            return Some(ordering);
        }
    }
}

/// Classify a known AppImage/Flatpak identity match; a missing version is
/// not evidence of a new installation.
pub fn classify_portable(incoming: Option<&str>, installed: Option<&str>) -> VersionRelation {
    incoming
        .zip(installed)
        .and_then(|(a, b)| compare_portable_versions(a, b))
        .map_or(VersionRelation::Unknown, VersionRelation::from)
}

/// Read only packages the native manager marks explicitly installed. `None`
/// means no supported reason query; it does not mean zero explicit packages.
pub fn list_explicit_native(
    manager: PackageManager,
) -> Result<Option<Vec<InstalledNativePackage>>, NativeQueryError> {
    list_explicit_native_with(manager, &mut run_capture)
}

pub fn list_explicit_native_with(
    manager: PackageManager,
    run: &mut Runner<'_>,
) -> Result<Option<Vec<InstalledNativePackage>>, NativeQueryError> {
    if manager != PackageManager::Pacman {
        return Ok(None);
    }
    let entries = read_rows(run, "pacman", &["-Qe"], parse_pacman)?;
    let mut packages = Vec::with_capacity(entries.len());
    for Row {
        name,
        version,
        architecture,
    } in entries
    {
        let version = version.ok_or(NativeQueryError::UnexpectedOutput("pacman"))?;
        packages.push(InstalledNativePackage {
            name,
            version,
            architecture,
        });
    }
    Ok(Some(packages))
}

const DEB_QUERY_FORMAT: &str =
    "-f=${Package}\\t${Architecture}\\t${db:Status-Status}\\t${db:Status-Eflag}\\t${Version}\\n";
const RPM_QUERY_FORMAT: &str = "%{NAME}\\t%{ARCH}\\t%{EPOCHNUM}\\t%{VERSION}\\t%{RELEASE}\\n";

struct Row {
    name: String,
    architecture: Option<String>,
    // A matching row without a trustworthy version cannot be ignored: it
    // means Unknown, not New. This also protects against partial installs.
    version: Option<String>,
}

type RowParser = fn(&str) -> Result<Option<Row>, ()>;

fn read_rows(
    run: &mut Runner<'_>,
    program: &'static str,
    args: &[&str],
    parse: RowParser,
) -> Result<Vec<Row>, NativeQueryError> {
    let out = run(&CommandSpec::new(program, args.iter().copied()))?;
    if !out.status.success() || !out.stderr.is_empty() {
        return Err(NativeQueryError::Failed(program));
    }
    parse_rows(program, &out.stdout, parse)
}

fn parse_rows(
    program: &'static str,
    stdout: &[u8],
    parse: RowParser,
) -> Result<Vec<Row>, NativeQueryError> {
    let bad = || NativeQueryError::UnexpectedOutput(program);
    let text = std::str::from_utf8(stdout).map_err(|_| bad())?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(row) = parse(line).map_err(|_| bad())? {
            rows.push(row);
        }
    }
    Ok(rows)
}

fn parse_pacman(line: &str) -> Result<Option<Row>, ()> {
    let mut fields = line.split_ascii_whitespace();
    let name = fields
        .next()
        .filter(|field| valid_identity(field))
        .ok_or(())?;
    let version = fields.next().filter(|v| valid_arch_version(v));
    if fields.next().is_some() {
        return Err(());
    }
    Ok(Some(Row {
        name: name.into(),
        architecture: None,
        version: version.map(str::to_owned),
    }))
}

fn parse_deb(line: &str) -> Result<Option<Row>, ()> {
    let [name, arch, status, error, version] = fields(line)?;
    if !valid_identity(name) {
        return Err(());
    }
    if matches!(status, "not-installed" | "config-files") && error == "ok" {
        return Ok(None);
    }
    if !valid_identity(arch) {
        return Err(());
    }
    let version = match status {
        "installed" if error == "ok" && valid_deb_version(version) => Some(version.into()),
        "installed" | "half-installed" | "unpacked" | "half-configured" | "triggers-awaited"
        | "triggers-pending" | "not-installed" | "config-files" => None,
        _ => return Err(()),
    };
    Ok(Some(Row {
        name: name.into(),
        architecture: Some(arch.into()),
        version,
    }))
}

fn parse_rpm(line: &str) -> Result<Option<Row>, ()> {
    let [name, arch, epoch, version, release] = fields(line)?;
    if !valid_identity(name) || !valid_identity(arch) {
        return Err(());
    }
    // EPOCHNUM formats packages without a stored epoch as 0.
    let evr = (epoch.parse::<u32>().is_ok()
        && epoch.bytes().all(|b| b.is_ascii_digit())
        && valid_rpm_part(version)
        && valid_rpm_part(release))
    .then(|| format!("{epoch}:{version}-{release}"));
    Ok(Some(Row {
        name: name.into(),
        architecture: Some(arch.into()),
        version: evr,
    }))
}

fn fields<const N: usize>(line: &str) -> Result<[&str; N], ()> {
    let mut split = line.split('\t');
    let mut fields = [""; N];
    for field in &mut fields {
        *field = split.next().ok_or(())?;
    }
    if split.next().is_some() {
        return Err(());
    }
    Ok(fields)
}

fn rpm_file_version(
    run: &mut Runner<'_>,
    path: &std::path::Path,
    name: &str,
    arch: Option<&str>,
    display_version: &str,
) -> Option<String> {
    let command = CommandSpec::new(
        "rpm",
        ["-qp", "--qf", RPM_QUERY_FORMAT, "--"]
            .iter()
            .map(std::ffi::OsString::from)
            .chain(std::iter::once(path.as_os_str().to_owned())),
    );
    let out = run(&command).ok()?;
    if !out.status.success() || !out.stderr.is_empty() {
        return None;
    }
    let mut rows = parse_rows("rpm", &out.stdout, parse_rpm).ok()?;
    if rows.len() != 1 {
        return None;
    }
    let row = rows.pop()?;
    let evr = row.version?;
    let (_, version_release) = evr.split_once(':')?;
    (row.name == name
        && row.architecture.as_deref() == arch
        && (display_version == version_release || display_version == evr))
        .then_some(evr)
}

fn compare_native(
    format: PackageFormat,
    incoming: &str,
    installed: &str,
    run: &mut Runner<'_>,
) -> Option<Ordering> {
    let compare = |run: &mut Runner<'_>, program, args: &[&str]| {
        let out = run(&CommandSpec::new(program, args.iter().copied())).ok()?;
        out.stderr.is_empty().then_some(out)
    };
    match format {
        PackageFormat::Arch => {
            let out = compare(run, "vercmp", &[incoming, installed])?;
            if !out.status.success() {
                return None;
            }
            match std::str::from_utf8(&out.stdout).ok()?.trim() {
                "-1" => Some(Ordering::Less),
                "0" => Some(Ordering::Equal),
                "1" => Some(Ordering::Greater),
                _ => None,
            }
        }
        PackageFormat::Deb => {
            for (predicate, ordering) in [
                ("eq", Ordering::Equal),
                ("lt", Ordering::Less),
                ("gt", Ordering::Greater),
            ] {
                let out = compare(
                    run,
                    "dpkg",
                    &["--compare-versions", incoming, predicate, installed],
                )?;
                if !out.stdout.is_empty() {
                    return None;
                }
                match out.status.code()? {
                    0 => return Some(ordering),
                    1 => continue,
                    _ => return None,
                }
            }
            None
        }
        PackageFormat::Rpm => match compare(run, "rpmdev-vercmp", &[incoming, installed])?
            .status
            .code()?
        {
            0 => Some(Ordering::Equal),
            11 => Some(Ordering::Greater),
            12 => Some(Ordering::Less),
            _ => None,
        },
        _ => None,
    }
}

fn valid_identity(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+._-".contains(&b))
}

fn valid_version(text: &str) -> bool {
    // Refuse options, missing values, and strings with formatting/control
    // characters. The native comparator still decides the actual ordering.
    text.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+_~^-:".contains(&b))
}

fn valid_deb_version(version: &str) -> bool {
    let (version, has_epoch) = if let Some((epoch, version)) = version.split_once(':') {
        if !epoch.bytes().all(|b| b.is_ascii_digit()) || epoch.parse::<i32>().is_err() {
            return false;
        }
        (version, true)
    } else {
        (version, false)
    };
    let upstream = if let Some((upstream, revision)) = version.rsplit_once('-') {
        if revision.is_empty()
            || !revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+~".contains(&b))
        {
            return false;
        }
        upstream
    } else {
        version
    };
    upstream.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && upstream
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+~-".contains(&b) || (has_epoch && b == b':'))
}

fn valid_rpm_part(text: &str) -> bool {
    valid_version(text) && !text.contains([':', '-'])
}

fn valid_arch_version(version: &str) -> bool {
    valid_version(version)
        && version.rsplit_once('-').is_some_and(|(pkgver, pkgrel)| {
            let pkgver = if let Some((epoch, pkgver)) = pkgver.split_once(':') {
                if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
                pkgver
            } else {
                pkgver
            };
            !pkgver.is_empty()
                && !pkgver.contains([':', '-'])
                && pkgrel
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::ExitStatus;

    use super::*;

    struct Reply<'a> {
        program: &'a str,
        args: &'a [&'a str],
        code: i32,
        stdout: &'a str,
        stderr: &'a str,
    }

    fn reply<'a>(program: &'a str, args: &'a [&'a str], code: i32, stdout: &'a str) -> Reply<'a> {
        Reply {
            program,
            args,
            code,
            stdout,
            stderr: "",
        }
    }

    fn fake<'a>(
        replies: &'a [Reply<'a>],
    ) -> impl FnMut(&CommandSpec) -> Result<Output, ProcessError> + 'a {
        let mut queue = replies.iter();
        move |spec| {
            let reply = queue.next().expect("unexpected command");
            assert!(!spec.privileged);
            assert_eq!(spec.program, Path::new(reply.program));
            assert_eq!(spec.args, reply.args);
            Ok(Output {
                status: ExitStatus::from_raw(reply.code << 8),
                stdout: reply.stdout.as_bytes().to_owned(),
                stderr: reply.stderr.as_bytes().to_owned(),
            })
        }
    }

    fn classify(format: PackageFormat, arch: &str, v: &str, replies: &[Reply<'_>]) -> VersionMatch {
        let mut metadata = PackageMetadata::empty();
        metadata.name = Some("example-app".into());
        metadata.version = Some(v.into());
        metadata.architecture = Some(arch.into());
        classify_metadata_with(
            format,
            &metadata,
            Path::new("/tmp/example.rpm"),
            &mut fake(replies),
        )
    }

    #[test]
    fn portable_ordering_and_ambiguity() {
        assert_eq!(
            classify_portable(Some("1.10"), Some("1.2")),
            VersionRelation::Upgrade
        );
        assert_eq!(
            classify_portable(Some("1.0.0"), Some("01")),
            VersionRelation::Same
        );
        assert_eq!(
            classify_portable(Some("2"), Some("3")),
            VersionRelation::Downgrade
        );
        assert_eq!(
            compare_portable_versions("999999999999999999999999", "10"),
            Some(Ordering::Greater)
        );
        for ambiguous in [
            None,
            Some(""),
            Some("1."),
            Some("1..2"),
            Some("v1.2"),
            Some("1.2-rc1"),
            Some("1.2 "),
        ] {
            assert_eq!(
                classify_portable(Some("1.0"), ambiguous),
                VersionRelation::Unknown
            );
        }
        for relation in [
            VersionRelation::New,
            VersionRelation::Same,
            VersionRelation::Downgrade,
            VersionRelation::Unknown,
        ] {
            assert!(!relation.allows_automatic_replacement());
            assert!(!relation.badge().is_empty());
        }
        assert!(VersionRelation::Upgrade.allows_automatic_replacement());
    }

    #[test]
    fn arch_retains_epochs_and_uses_all_vercmp_outcomes() {
        for (out, expected) in [
            ("1\n", VersionRelation::Upgrade),
            ("0\n", VersionRelation::Same),
            ("-1\n", VersionRelation::Downgrade),
            ("no result\n", VersionRelation::Unknown),
        ] {
            let result = classify(
                PackageFormat::Arch,
                "any",
                "2:1.0-1",
                &[
                    reply(
                        "pacman",
                        &["-Q"],
                        0,
                        "example-app-tools 3:4.0-1\nexample-app 1:4.0-2\n",
                    ),
                    reply("vercmp", &["2:1.0-1", "1:4.0-2"], 0, out),
                ],
            );
            assert_eq!(result.relation, expected);
            assert_eq!(result.installed_version.as_deref(), Some("1:4.0-2"));
        }
    }

    #[test]
    fn absence_is_not_inferred_from_errors_or_uncertain_versions() {
        assert_eq!(
            classify(
                PackageFormat::Arch,
                "any",
                "1-1",
                &[reply("pacman", &["-Q"], 0, "example-app-tools 1.0-1\n"),]
            )
            .relation,
            VersionRelation::New
        );
        assert_eq!(
            classify(PackageFormat::Arch, "any", "missing", &[]).relation,
            VersionRelation::Unknown
        );
        for query in [
            reply("pacman", &["-Q"], 1, ""),
            Reply {
                stderr: "database warning",
                ..reply("pacman", &["-Q"], 0, "")
            },
            reply("pacman", &["-Q"], 0, "example-app\n"),
            reply(
                "pacman",
                &["-Q"],
                0,
                "example-app 1.0-1\nexample-app 1.0-1\n",
            ),
        ] {
            assert_eq!(
                classify(PackageFormat::Arch, "any", "1-1", &[query]).relation,
                VersionRelation::Unknown
            );
        }
    }

    #[test]
    fn deb_matches_architecture_and_uses_native_predicates_with_full_version() {
        let result = classify(
            PackageFormat::Deb,
            "amd64",
            "2:1.2~rc1-1",
            &[
                reply(
                    "dpkg-query",
                    &["-W", DEB_QUERY_FORMAT],
                    0,
                    "example-app\ti386\tinstalled\tok\t2:9.0-1\nexample-app\tamd64\tinstalled\tok\t2:1.2-1\n",
                ),
                reply(
                    "dpkg",
                    &["--compare-versions", "2:1.2~rc1-1", "eq", "2:1.2-1"],
                    1,
                    "",
                ),
                reply(
                    "dpkg",
                    &["--compare-versions", "2:1.2~rc1-1", "lt", "2:1.2-1"],
                    0,
                    "",
                ),
            ],
        );
        assert_eq!(result.relation, VersionRelation::Downgrade);
        assert_eq!(result.installed_version.as_deref(), Some("2:1.2-1"));
        assert_eq!(
            classify(
                PackageFormat::Deb,
                "amd64",
                "1.0",
                &[reply(
                    "dpkg-query",
                    &["-W", DEB_QUERY_FORMAT],
                    0,
                    "example-app\tall\tinstalled\tok\t1.0\n"
                ),]
            )
            .relation,
            VersionRelation::Unknown
        );
        assert_eq!(
            classify(
                PackageFormat::Deb,
                "amd64",
                "1.0",
                &[reply(
                    "dpkg-query",
                    &["-W", DEB_QUERY_FORMAT],
                    0,
                    "example-app\tamd64\thalf-configured\tok\t0.9\n"
                ),]
            )
            .relation,
            VersionRelation::Unknown
        );
        assert_eq!(
            classify(
                PackageFormat::Deb,
                "amd64",
                "1.0",
                &[reply(
                    "dpkg-query",
                    &["-W", DEB_QUERY_FORMAT],
                    0,
                    "example-app\tamd64\tconfig-files\tok\t0.9\n"
                ),]
            )
            .relation,
            VersionRelation::New
        );
    }

    #[test]
    fn deb_rejects_invalid_versions_even_when_no_installed_row_would_match() {
        for invalid in ["1.0-", "v1.0", "1.0_1", "x:1.0", "2147483648:1", "1:bad"] {
            assert_eq!(
                classify(PackageFormat::Deb, "amd64", invalid, &[]).relation,
                VersionRelation::Unknown
            );
        }
        assert!(valid_deb_version("2:1.0-rc1-1+deb12u1~bpo"));
        assert!(valid_deb_version("1.0"));
    }

    #[test]
    fn deb_refuses_ambiguous_arch_independent_and_broken_matches() {
        for (arch, stdout) in [
            (
                "amd64",
                "example-app\tamd64\tinstalled\tok\t1.0\nexample-app\tall\tinstalled\tok\t2.0\n",
            ),
            (
                "all",
                "example-app\tamd64\tinstalled\tok\t1.0\nexample-app\tall\tinstalled\tok\t2.0\n",
            ),
            (
                "amd64",
                "example-app\tamd64\tconfig-files\treinstreq\t1.0\n",
            ),
        ] {
            let result = classify(
                PackageFormat::Deb,
                arch,
                "3.0",
                &[reply("dpkg-query", &["-W", DEB_QUERY_FORMAT], 0, stdout)],
            );
            assert_eq!(result.relation, VersionRelation::Unknown);
        }
    }

    #[test]
    fn rpm_queries_incoming_epoch_and_refuses_multiple_installed_versions() {
        let incoming = || {
            reply(
                "rpm",
                &["-qp", "--qf", RPM_QUERY_FORMAT, "--", "/tmp/example.rpm"],
                0,
                "example-app\tx86_64\t3\t1.0\t1.fc42\n",
            )
        };
        let result = classify(
            PackageFormat::Rpm,
            "x86_64",
            "1.0-1.fc42",
            &[
                incoming(),
                reply(
                    "rpm",
                    &["-qa", "--qf", RPM_QUERY_FORMAT],
                    0,
                    "example-app\tx86_64\t2\t5.0\t2.fc42\n",
                ),
                reply("rpmdev-vercmp", &["3:1.0-1.fc42", "2:5.0-2.fc42"], 11, ""),
            ],
        );
        assert_eq!(result.relation, VersionRelation::Upgrade);
        assert_eq!(result.installed_version.as_deref(), Some("2:5.0-2.fc42"));
        let result = classify(
            PackageFormat::Rpm,
            "x86_64",
            "1.0-1.fc42",
            &[
                incoming(),
                reply(
                    "rpm",
                    &["-qa", "--qf", RPM_QUERY_FORMAT],
                    0,
                    "example-app\tx86_64\t2\t5.0\t2.fc42\nexample-app\tx86_64\t2\t4.0\t1.fc42\n",
                ),
            ],
        );
        assert_eq!(result.relation, VersionRelation::Unknown);
        assert!(result.installed_version.is_none());
    }

    #[test]
    fn explicit_list_never_guesses_installation_reasons() {
        let entries = list_explicit_native_with(
            PackageManager::Pacman,
            &mut fake(&[reply("pacman", &["-Qe"], 0, "example-app 2:1.0-1\n")]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(entries[0].name, "example-app");
        assert_eq!(entries[0].version, "2:1.0-1");
        assert!(
            list_explicit_native_with(PackageManager::Dnf, &mut fake(&[]))
                .unwrap()
                .is_none()
        );
        assert!(
            list_explicit_native_with(
                PackageManager::Pacman,
                &mut fake(&[reply("pacman", &["-Qe"], 1, ""),])
            )
            .is_err()
        );
    }
}
