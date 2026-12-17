# Vendored: xterm.js

The terminal of Home's shell (F28). These are the prebuilt files of the npm
packages, unchanged. There is no Node and no bundler in this project; the
files are committed as they are.

| File | Package | Version | Licence |
| --- | --- | --- | --- |
| `xterm.js`, `xterm.css` | `@xterm/xterm` | 6.0.0 | MIT (`LICENSE-xterm`) |
| `addon-fit.js` | `@xterm/addon-fit` | 0.11.0 | MIT (`LICENSE-addon-fit`) |

SHA-256 of the files as committed:

```
14903579ff54664cd72f8e8699e6961a6272c21863ec1c3b118cdc8af5d4a972  xterm.js
854a7c0fb70e8b1a083c16797ab827299fb18744f5ad34f227b48337e33293c6  xterm.css
ba3ea256ce0620a0992a197d6c9baea64823fc93d8da07a9e366ca9943c18527  addon-fit.js
```

The files came from `https://registry.npmjs.org/@xterm/<name>/-/<name>-<version>.tgz`.
Each tarball was checked against the registry's `dist.integrity` (sha512)
before the files were copied. The `sourceMappingURL` comment at the end of
`xterm.js` and `addon-fit.js` names a `.map` file that is not shipped; only an
open inspector asks for it.

To update: download the new tarballs into an empty directory, check their
integrity, copy the same three files and the two licences, and change this
file.
