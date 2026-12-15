# Alpine apk-tools-static

Vendored static `apk` binary for the Ferrite live initramfs.

- `apk.static`: from `apk-tools-static-3.0.12-r0.apk` (Alpine `latest-stable`, x86_64)
  - Source package: https://gitlab.alpinelinux.org/alpine/apk-tools
  - License: GPL-2.0-only
  - SHA256: `45a313a83e21e161b6bdaf843cd65e81a9e5b4f7a3a51b3e1345e3e88c792132`
- `keys/*.rsa.pub`: from `alpine-keys-2.6-r0.apk`
  - Package SHA256: `7da53029da16114e6879e074b59ef3f5a8aab42c01865b91c35f3715d3fd6afb`
- `ca-certificates.crt`: from `ca-certificates-bundle-20261020-r0.apk`
  - Package SHA256: `71e9b0df65600594dd5d68b623990ac5fee3612d586baefbe77bdd71e9f91248`

The Windows initramfs builder copies these files into `/bin/apk`,
`/etc/apk/keys/` and `/etc/ssl/certs/`. The default repositories point to
Alpine v3.25 (`main` and `community`).
