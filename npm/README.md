# npm packages

Three packages, published manually in this order:

1. `confwhich-linux-x64` — the static musl binary for linux/x64
2. `confwhich-linux-arm64` — the static musl binary for linux/arm64
3. `confwhich` — the launcher; resolves the right binary package at run
   time via `optionalDependencies` (npm installs only the one matching
   the platform's `os`/`cpu`). No postinstall scripts, no downloads.

## First publish (manual)

Binaries come from the GitHub Release that the release workflow attaches
on a tag. For each platform package:

```sh
gh release download v0.1.0 -p 'confwhich-v0.1.0-x86_64-unknown-linux-musl.tar.gz'
tar xzf confwhich-v0.1.0-x86_64-unknown-linux-musl.tar.gz
mkdir -p npm/confwhich-linux-x64/bin
mv confwhich npm/confwhich-linux-x64/bin/
cd npm/confwhich-linux-x64
npm publish --access public
```

Repeat for `confwhich-linux-arm64` with the
`aarch64-unknown-linux-musl` tarball. Then the main package:

```sh
cd npm/confwhich
npm publish --access public
```

The binary packages must be published **before** the main package so the
optionalDependencies resolve at install time. Later releases: bump
`version` in all three `package.json` files and repeat.

## Local test (no publishing)

```sh
cargo build --release
mkdir -p npm/confwhich/bin
cp target/release/confwhich npm/confwhich/bin/
node npm/confwhich/bin/confwhich.js --version
```

The launcher falls back to `bin/confwhich` next to the script when the
platform package is absent, which is exactly what the fallback path does
in production. Call it exactly like the installed binary
(`node bin/confwhich.js --version`, `node bin/confwhich.js -- git status`)
— the script forwards `argv.slice(2)`.
