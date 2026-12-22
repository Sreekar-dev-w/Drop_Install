//! CPU architecture detection and cross-format architecture mapping.

use serde::{Deserialize, Serialize};

/// A canonical CPU architecture, normalised across package formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arch {
    X86_64,
    Aarch64,
    X86,
    Armv7,
    Armv6,
    Riscv64,
    Ppc64le,
    Ppc64,
    S390x,
    Loong64,
    /// Architecture we can name but do not reason about.
    Other(String),
}

impl Arch {
    /// Canonical (uname-style) name.
    pub fn canonical(&self) -> String {
        match self {
            Arch::X86_64 => "x86_64".into(),
            Arch::Aarch64 => "aarch64".into(),
            Arch::X86 => "i686".into(),
            Arch::Armv7 => "armv7".into(),
            Arch::Armv6 => "armv6".into(),
            Arch::Riscv64 => "riscv64".into(),
            Arch::Ppc64le => "ppc64le".into(),
            Arch::Ppc64 => "ppc64".into(),
            Arch::S390x => "s390x".into(),
            Arch::Loong64 => "loong64".into(),
            Arch::Other(name) => name.clone(),
        }
    }
}

impl std::fmt::Display for Arch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Architecture of the machine DropInstall runs on.
pub fn host_arch() -> Arch {
    from_rust_arch(std::env::consts::ARCH)
}

fn from_rust_arch(arch: &str) -> Arch {
    match arch {
        "x86_64" => Arch::X86_64,
        "aarch64" => Arch::Aarch64,
        "x86" => Arch::X86,
        "arm" => Arch::Armv7,
        "riscv64" => Arch::Riscv64,
        "s390x" => Arch::S390x,
        "powerpc64le" => Arch::Ppc64le,
        "powerpc64" => Arch::Ppc64,
        "loongarch64" => Arch::Loong64,
        other => Arch::Other(other.to_string()),
    }
}

/// Map a Debian `Architecture:` field value.
pub fn from_debian(value: &str) -> Arch {
    match value {
        "amd64" | "x86-64" => Arch::X86_64,
        "i386" | "i486" | "i586" | "i686" | "x86" | "any-i386" => Arch::X86,
        "arm64" | "aarch64" => Arch::Aarch64,
        "armhf" => Arch::Armv7,
        "armel" => Arch::Armv6,
        "riscv64" => Arch::Riscv64,
        "ppc64el" | "ppc64le" => Arch::Ppc64le,
        "ppc64" | "powerpc" => Arch::Ppc64,
        "s390x" => Arch::S390x,
        "loong64" | "loongarch64" => Arch::Loong64,
        other => Arch::Other(other.to_string()),
    }
}

/// Map an RPM `ARCH:` field value.
pub fn from_rpm(value: &str) -> Arch {
    match value {
        "x86_64" | "amd64" => Arch::X86_64,
        "i386" | "i486" | "i586" | "i686" => Arch::X86,
        "aarch64" | "arm64" => Arch::Aarch64,
        "armv7hl" | "armv7l" => Arch::Armv7,
        "armv6hl" | "armv6l" => Arch::Armv6,
        "riscv64" => Arch::Riscv64,
        "ppc64le" => Arch::Ppc64le,
        "ppc64" | "ppc64iseries" => Arch::Ppc64,
        "s390x" => Arch::S390x,
        "loongarch64" => Arch::Loong64,
        other => Arch::Other(other.to_string()),
    }
}

/// Map a pacman `arch =` value from `.PKGINFO`.
pub fn from_pacman(value: &str) -> Arch {
    match value {
        "x86_64" => Arch::X86_64,
        "i686" | "i386" => Arch::X86,
        "aarch64" => Arch::Aarch64,
        "armv7h" | "armv6h" => Arch::Armv7,
        "riscv64" => Arch::Riscv64,
        "ppc64le" => Arch::Ppc64le,
        "s390x" => Arch::S390x,
        "loong64" | "loongarch64" => Arch::Loong64,
        other => Arch::Other(other.to_string()),
    }
}

/// Map an ELF `e_machine` value.
pub fn from_elf_machine(machine: u16) -> Arch {
    match machine {
        3 => Arch::X86,
        8 | 20 => Arch::Ppc64, // mips/ppc big-endian kept coarse
        21 => Arch::Ppc64,
        22 => Arch::S390x,
        40 => Arch::Armv7,
        62 => Arch::X86_64,
        183 => Arch::Aarch64,
        243 => Arch::Riscv64,
        258 => Arch::Loong64,
        other => Arch::Other(format!("elf-machine-{other}")),
    }
}

/// Architectures that are package-independent and installable anywhere.
const UNIVERSAL_ARCHES: &[&str] = &["all", "noarch", "any", "src"];

/// Whether a package architecture can run on `host`.
///
/// Arch-independent packages (`all`, `noarch`, `any`) are always accepted.
/// Everything else is deliberately strict: foreign or ambiguous
/// architectures are reported as mismatches instead of being force-
/// installed. 32-bit packages on 64-bit hosts are *not* accepted
/// automatically because that requires multiarch configuration DropInstall
/// cannot verify safely.
pub fn compatible(host: &Arch, package: &Arch) -> Result<(), String> {
    if UNIVERSAL_ARCHES.contains(&package.canonical().as_str()) {
        return Ok(());
    }
    if host == package {
        return Ok(());
    }
    match (host, package) {
        (Arch::Other(_), _) | (_, Arch::Other(_)) => Err(format!(
            "package architecture “{package}” is not recognised as compatible with this system (“{host}”)"
        )),
        _ => Err(format!(
            "package architecture “{package}” does not match this system (“{host}”)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_arch_is_recognised() {
        let arch = host_arch();
        assert!(
            matches!(
                arch,
                Arch::X86_64 | Arch::Aarch64 | Arch::X86 | Arch::Riscv64 | Arch::Other(_)
            ),
            "unexpected host arch {arch:?}"
        );
    }

    #[test]
    fn debian_mapping() {
        assert_eq!(from_debian("amd64"), Arch::X86_64);
        assert_eq!(from_debian("arm64"), Arch::Aarch64);
        assert_eq!(from_debian("i386"), Arch::X86);
        assert_eq!(from_debian("ppc64el"), Arch::Ppc64le);
        assert_eq!(from_debian("mipsel"), Arch::Other("mipsel".into()));
    }

    #[test]
    fn rpm_mapping() {
        assert_eq!(from_rpm("x86_64"), Arch::X86_64);
        assert_eq!(from_rpm("aarch64"), Arch::Aarch64);
        assert_eq!(from_rpm("armv7hl"), Arch::Armv7);
        assert_eq!(from_rpm("noarch"), Arch::Other("noarch".into()));
    }

    #[test]
    fn pacman_mapping() {
        assert_eq!(from_pacman("x86_64"), Arch::X86_64);
        assert_eq!(from_pacman("aarch64"), Arch::Aarch64);
        assert_eq!(from_pacman("any"), Arch::Other("any".into()));
    }

    #[test]
    fn elf_machine_mapping() {
        assert_eq!(from_elf_machine(62), Arch::X86_64);
        assert_eq!(from_elf_machine(183), Arch::Aarch64);
        assert_eq!(from_elf_machine(3), Arch::X86);
        assert_eq!(from_elf_machine(40), Arch::Armv7);
        assert_eq!(from_elf_machine(243), Arch::Riscv64);
        assert!(matches!(from_elf_machine(9999), Arch::Other(_)));
    }

    #[test]
    fn compatibility_rules() {
        let host = Arch::X86_64;
        assert!(compatible(&host, &Arch::X86_64).is_ok());
        assert!(compatible(&host, &Arch::Aarch64).is_err());
        assert!(compatible(&host, &Arch::X86).is_err());
        assert!(compatible(&host, &Arch::Other("noarch".into())).is_ok());
        assert!(compatible(&host, &Arch::Other("all".into())).is_ok());
        assert!(compatible(&host, &Arch::Other("mipsel".into())).is_err());
        let unknown_host = Arch::Other("weird".into());
        assert!(compatible(&unknown_host, &unknown_host).is_ok());
        assert!(compatible(&unknown_host, &Arch::X86_64).is_err());
        assert!(compatible(&unknown_host, &Arch::Other("any".into())).is_ok());
    }
}
