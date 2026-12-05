# Vendored licence texts

These crates publish no licence file in their crates.io package. The texts here are copied verbatim from their upstream repositories (checked 2026-12-05):

- `webview2-rs.txt` (webview2-com, webview2-com-sys, webview2-com-macros): https://github.com/wravery/webview2-rs/blob/edc2caf886175ccaebe86078c9cfe1ae2a187328/LICENSE
- `dlopen2.txt` (dlopen2, dlopen2_derive): https://github.com/OpenByteDev/dlopen2/blob/master/LICENSE
- `objc2.txt` (objc2, objc2-encode, objc2-foundation, block2; MIT per the repository LICENSE.md): https://github.com/madsmtm/objc2/blob/main/LICENSE-MIT.txt
- `rust-alloc-no-stdlib.txt` (alloc-stdlib): https://github.com/dropbox/rust-alloc-no-stdlib/blob/0a81fd6928ea3b33c8cd484aa4575d50ffb98012/LICENSE (identical to the LICENSE shipped in alloc-no-stdlib 3.0.0)

The objc2 maintainer has an open question about whether the repository-root notice covers every contributor (https://github.com/madsmtm/objc2/issues/826); the file above is the notice the project itself publishes.

Crates that publish no file but offer Apache-2.0 or MPL-2.0 get the standard text of that licence from another package in the build.
