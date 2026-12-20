# GLib security backport

Cargo uses the local glib 0.18.5 crate for the GTK 3 dependency tree.
The crates.io archive has SHA-256
`233daaf6e83ae6a12a52055f568f9d7cf4671dabb78ff9560ab6da230ce00ee5`.

The only change is the [upstream fix](https://github.com/gtk-rs/gtk-rs-core/pull/1343)
for [RUSTSEC-2024-0429](https://rustsec.org/advisories/RUSTSEC-2024-0429.html)
in `src/variant_iter.rs`. The output pointer passed to GLib is mutable.
The version remains 0.18.5, so version-only scanners may still flag it.

Remove the Cargo patch and this copy once the Linux dependency tree uses
glib 0.20 or newer throughout. Regenerate the lockfile and check with
`cargo tree --target x86_64-unknown-linux-gnu -i glib`.
