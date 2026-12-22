//! Command-line arguments.
//!
//! Positional file arguments are how the desktop environment hands packages
//! to DropInstall when the user double-clicks a file (the `Exec=` line of
//! the registered desktop entry forwards `%f`/`%F` here).

use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "dropinstall",
    version,
    about = "DropInstall — inspect and install .deb, .rpm, .AppImage and Arch packages",
    long_about = None
)]
pub struct Arguments {
    /// Package files to open (supplied by the desktop environment when a
    /// supported file is double-clicked, or by the user on the command line).
    #[arg(value_name = "FILE", verbatim_doc_comment)]
    pub files: Vec<PathBuf>,

    /// Detect and print system information as JSON, then exit.
    #[arg(long)]
    pub print_system: bool,

    /// Inspect the given files and print their metadata as JSON, then exit
    /// (no GUI). Useful for scripting and for automated tests.
    #[arg(long)]
    pub inspect: bool,
}

impl Arguments {
    /// Parse from the process arguments.
    pub fn parse_args() -> Self {
        <Self as Parser>::parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_arguments() {
        let args =
            Arguments::parse_from(["dropinstall", "/tmp/a.deb", "/tmp/b.AppImage", "--inspect"]);
        assert_eq!(args.files.len(), 2);
        assert!(args.inspect);
        assert!(!args.print_system);
    }

    #[test]
    fn defaults_are_clean() {
        let args = Arguments::parse_from(["dropinstall"]);
        assert!(args.files.is_empty());
        assert!(!args.inspect);
        assert!(!args.print_system);
    }

    #[test]
    fn accepts_dashes_in_filenames_via_separator() {
        // Files starting with `-` must be passable after `--`.
        let args = Arguments::parse_from(["dropinstall", "--", "-weird-name.deb"]);
        assert_eq!(args.files, vec![PathBuf::from("-weird-name.deb")]);
    }
}
