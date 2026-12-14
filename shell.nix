# Development and build environment for every script (no flakes). Enter it
# with `nix-shell`, or automatically through direnv (`.envrc`). rustup reads
# rust-toolchain.toml and installs the aarch64-unknown-linux-gnu target.
let
  pkgs = import (fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/6dadaf4375be35033e1c84395adbd53ff5fded96.tar.gz";
    sha256 = "1g9sadx7zszll972hlv78675vc5vz2iw8v9jzs4338ccx8gzp48g";
  }) { };
in
pkgs.mkShell {
  packages = with pkgs; [ rustup cargo-lambda zig cacert cargo-deny cargo-machete git curl ];
}
