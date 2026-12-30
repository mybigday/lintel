# Release

A version is the npm package `react-native-lintel` and one prebuilt package per platform
(`react-native-lintel-<platform>-<arch>`, `scripts/prebuilt.mjs`). All of them have the version of
`package.json`. `react-native-lintel` names the prebuilt packages as optional dependencies, so npm
installs only the one for the machine.

## Steps

1. Set `version` in `package.json`, commit, and push a tag `v<version>`.
2. The Release workflow makes a draft GitHub release of the tag, with `react-native-lintel` and
   the Linux and Windows packages (x64 and arm64) as `.tgz` files.
3. macOS, on an Apple silicon Mac of ours (while this repository is private, GitHub's macOS
   minutes cost ten times Linux's): in a clean checkout of the tag, run
   `scripts/release-mac.sh <out>`. It builds arm64 and x64 (cross-built) and packs both. Add
   the two `.tgz` files to the draft release (`gh release upload v<version> <out>/*.tgz`).
4. Run the Publish workflow with the tag. It checks that all seven packages are there,
   publishes the prebuilt packages first and `react-native-lintel` last, then publishes the
   release.

## Trusted publishing

The Publish workflow has no npm token: npm trusts `.github/workflows/publish.yml` of
`mybigday/lintel` (OIDC). npm sets this per package, and only for a package that exists, so the
first version of a new package is published by hand, by a maintainer with 2FA:

```sh
npm publish react-native-lintel-<platform>-<arch>-<version>.tgz --access public   # each of six
npm publish react-native-lintel-<version>.tgz --access public                      # last
npm trust github <package> --repo mybigday/lintel --file publish.yml --allow-publish
```

The Publish workflow skips versions that are on npm already, so it can run after a first
publish by hand (it then only publishes the GitHub release).

## What a prebuilt addon holds

`scripts/build-native.mjs --prebuilt`:

- No pack key: the packaging writes each app's key into its copy of the addon (the pack key
  slot, `native/build.rs` and `packaging/pack-key.mjs`).
- No path of the build machine: source paths are remapped (`--remap-path-prefix`,
  `-ffile-prefix-map`), and on macOS the GStreamer rpath is only the installed framework's
  and the app bundle's.
- Linux: our WPE WebKit build in `lib/` (the `wpe` action sets `LINTEL_WPE_DIR`).

GStreamer on Windows: x64 uses the 1.26 MSI packages, arm64 the 1.28 installer (the first
release with an ARM64 build).
