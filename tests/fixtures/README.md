`example.flatpak` is a standalone test fixture generated locally with `ostree commit`
and `flatpak build-bundle` (no remote or installation). The test ref is
`app/org.example.DropInstallFixture/x86_64/stable`. Its tree contains only an
application metadata file and a dummy shell script; tests never run the script.
