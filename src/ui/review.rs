//! Review a structurally inspected package against installed state.

use crate::config::AppPaths;
use crate::package::{
    Inspection, InstallMethod,
    version::{self, VersionMatch, VersionRelation},
};
use crate::registry::{self, PreparedImport};

pub struct Review {
    pub inspection: Inspection,
    pub version: VersionMatch,
    pub appimage: Option<PreparedImport>,
    pub staged: Option<crate::security::staging::StagedPackage>,
    pub problem: Option<String>,
}

pub fn prepare(
    inspection: Inspection,
    paths: &AppPaths,
    system: &crate::system::SystemInfo,
) -> Review {
    let mut review = Review {
        inspection,
        version: simple(VersionRelation::Unknown),
        appimage: None,
        staged: None,
        problem: None,
    };
    if !review.inspection.compatibility.compatible {
        return review;
    }
    if matches!(review.inspection.method, InstallMethod::AppImageIntegration) {
        match registry::prepare(paths, &review.inspection.path) {
            Ok(prepared) => {
                review.inspection = prepared.inspection(system);
                if !review.inspection.compatibility.compatible {
                    return review;
                }
                review.version = if let Some(record) = &prepared.existing {
                    let installed = record.current.version.clone();
                    VersionMatch {
                        relation: if record.current.sha256 == prepared.candidate.sha256 {
                            VersionRelation::Same
                        } else {
                            version::classify_portable(
                                prepared.candidate.version.as_deref(),
                                installed.as_deref(),
                            )
                        },
                        installed_version: installed,
                    }
                } else if crate::integration::appimage::list(paths)
                    .iter()
                    .any(|legacy| legacy.name.eq_ignore_ascii_case(&prepared.candidate.name))
                {
                    review.problem = Some("A v0.1 AppImage integration has this name. It has no verified version record and will not be replaced or migrated automatically.".into());
                    simple(VersionRelation::Unknown)
                } else {
                    simple(VersionRelation::New)
                };
                review.appimage = Some(prepared);
            }
            Err(error) => review.problem = Some(error.to_string()),
        }
    } else if !matches!(review.inspection.method, InstallMethod::Unsupported { .. }) {
        match crate::security::staging::stage(&review.inspection, system) {
            Ok(staged) => {
                review.version = classify(&staged.inspection);
                let mut display = staged.inspection.clone();
                display.path = review.inspection.path;
                display.file_name = review.inspection.file_name;
                review.inspection = display;
                review.staged = Some(staged);
            }
            Err(error) => review.problem = Some(error),
        }
    }
    review
}

pub fn classify(inspection: &Inspection) -> VersionMatch {
    match inspection.method {
        InstallMethod::Native { .. } => version::classify_native(inspection),
        InstallMethod::FlatpakUser => {
            let Some(id) = inspection.metadata.name.as_deref() else {
                return simple(VersionRelation::Unknown);
            };
            let Ok(Some(apps)) = crate::installer::inventory::user_flatpaks() else {
                return simple(VersionRelation::Unknown);
            };
            let mut matches = apps.into_iter().filter(|app| app.id == id);
            let Some(installed) = matches.next() else {
                return simple(VersionRelation::New);
            };
            // A reference does not pin an application version. Even with a
            // matching app ID we leave updates to Flatpak's configured origin.
            VersionMatch {
                relation: VersionRelation::Unknown,
                installed_version: (matches.next().is_none() && !installed.version.is_empty())
                    .then_some(installed.version),
            }
        }
        _ => simple(VersionRelation::Unknown),
    }
}

fn simple(relation: VersionRelation) -> VersionMatch {
    VersionMatch {
        relation,
        installed_version: None,
    }
}
