# Release builds and notices

Build release binaries with the exact stable Rust version in `rust-toolchain.toml`.
The workspace `rust-version` is the minimum supported compiler, not the release
build pin. Validate a pin change with the normal CI checks and a locked Windows
release build of the shell and brain.

## Windows installer

On Windows, unpack the [NSIS 3.13 portable ZIP](https://sourceforge.net/projects/nsis/files/NSIS%203/3.13/nsis-3.13.zip/download)
and put its `makensis.exe` on `PATH`. Use a shell with the normal Rust/MSVC build
tools (Git Bash's `link.exe` must not shadow the MSVC linker). From the workspace, run:

```console
cargo xtask package-windows target/package
```

Use a new directory with an existing parent. The task builds the locked x64 MSVC
release shell and brain together, checks their release identity without running
them, then writes `kumochi.exe`, `kumochid.exe`, `LICENSE`, `third-party.txt` and
`Kumochi-Setup.exe`. The Cargo build cache is `target/package-windows-build`. A
failed command can leave an incomplete output directory; it never reuses one.

Setup is unsigned and needs no elevation. It installs into a new directory under
the current user's `LocalAppData\Programs` by default; choose another new directory
for a rehearsal. If Setup fails after creating the directory, it can leave an
incomplete installation there; use a new directory to retry.
Run `Uninstall.exe` from the installation directory to remove
the files Setup owns. The uninstaller refuses an absent or mismatched install
record and leaves unrelated files in place. Neither command starts Kumochi,
registers a shortcut, or changes application profiles or credentials.

This packages the current GPUI release shell, not the development NativeShell shell.
The installer uses NSIS's [Zlib-licensed core, zlib compressor and System plug-in](https://nsis.sourceforge.io/License).
System calls Windows to claim the new directory atomically and compare the installed
path exactly before deleting files. The compiler itself does not ship. This is not an invitation
package: the [voice DLL license and native checks](voice-natives.md) must be closed
before those DLLs can be added, and model weights are never bundled. Profile
provisioning, uninstall data choices, signing and updates are separate work.

## Source-package notices

`cargo xtask notices` generates `assets/licenses/third-party.txt`. `--check` compares it
with a fresh generation and fails if it is missing or stale. Neither command launches
Kumochi, accesses its accounts or downloads voice assets.

The notices must not invent a copyright holder or year, or attach a grant to the
wrong crate or asset. The check fails if an input it covers can't be read or verified,
or if the generated file is missing or stale. This is a source-package notice, not a
complete audit of the linked product. Before any distribution, packaging must audit
the actual linked installer and bundled files and close any remaining notice gaps.

The Windows closure starts at `kumochi-shell` and `kumochi-brain`, with their shipped
default features. Locked, platform-filtered Cargo metadata supplies package identities
and license paths. `cargo tree --locked --target x86_64-pc-windows-msvc -p kumochi-shell
-p kumochi-brain --edges normal` supplies the production-root selection: workspace
metadata alone unifies development features and otherwise includes test-only optional
dependencies. Build/dev edges and workspace-owned packages are not included. The
normal-edge graph deliberately keeps proc-macro crates and their host dependencies,
since code expanded by those macros ships. Ambiguous name/version identities fail
rather than guessing a package source.

The generator reads `deny.toml`'s license allow list, named exceptions and confidence
threshold. SPDX expressions select one permitted OR branch and every required AND
part, preferring license texts found in the package's files. If text for a permitted
choice is missing, the output names the choice and uses canonical SPDX text. A required
`WITH` in a package's declared expression has no canonical text here, so it fails generation. It
preserves actual copyright notices, including continuations and scope, from the
package rather than turning them into a list of guessed holders. Where the published
legal files and source headers have no copyright line, it labels attribution from
the manifest's authors or repository. If authors aren't listed, it says “The <crate>
authors” without asserting a holder or year. A selected MPL-2.0 grant also carries an
exact-version source URL. No permitted choice, no usable attribution, or no
identifiable text for a `license-file` without an expression fails closed.

Identical license texts are grouped. Nested legal files and leading Rust comments
appear separately; they cannot satisfy the crate's own SPDX expression. Native
headers are considered in crates with a Cargo build target, not in unrelated C
tools packaged with Rust-only crates. This doesn't resolve every compilation
condition. Versioned exclusions in `notices/sources.rs` name known nonshipping inputs.
Versioned entries in `notices/sources/scoped.rs` retain specific non-leading grants
and the Perl sources for two ring Windows x64 objects. Missing or ambiguous selected
text, or a rule for a crate that no longer ships, fails the check.

Other non-leading comments, embedded shaders and data loaded by `include_str!` or
`include_bytes!`, symlinked directories, folders named `fixtures`, `examples` or
`tests`, and generated or assembly sources beyond the ones handled here aren't
covered. The scan also omits the root build script and standard fixture and
benchmark directories. A git package may inherit its repository's top-level license.
Dependency changes require regeneration and review of the changed output.

Some published crates omit their repository's license files. Their exact-version
upstream texts live in `assets/licenses/upstream/<name>-<version>/`, with a provenance
notice naming the source revision, URL and text hash. Those files are reviewed input,
not a generic-license fallback. The generator never fetches them automatically and
cannot silently reuse one version's text for a new version.

`assets/licenses/inventory.json` separately pins model files, native libraries and
embedded Lucide/Feather icons. It records sources, licenses and required notice texts.
Every current voice-manifest file must be covered exactly once with its hash and source;
the icon package revision must match. The pinned native GPUI asset bundle contains icons,
not its web-story fonts. New embedded fonts or a new asset license require review.

Parakeet's CC-BY-4.0 model attribution includes its ONNX/int8 conversion.
Phonon and Juniper notices use the retained Gradium Phonon Apache-2.0 grant, not
GPUI's separately attributed Apache text. The native
runtime's existing Eigen MPL-2.0 and Boost BSL-1.0 exceptions do not broaden crate policy.
The full retained ONNX Runtime notice includes optional components; carrying that notice
does not establish their presence or an exact-build SBOM. The additional prerequisites
in [voice-natives.md](voice-natives.md) still apply before packaging the DLLs.

Output keeps handwritten source notices first, asset notices second and grouped crate
license texts last. CI checks freshness; this is the notice file for packaging and About.
