{
  description = "Compare how Electrum clients scan a wallet, measured through bwk-mitm";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/ddb397fda8b255035d717e1d2b9170f57a8edfc7";
    # bwk-bitcoin/bwk PR #190 head, based on bfa87e38.
    bwk = {
      url = "github:ws-plaude/bwk/a6d09a70a4981571bca5bb59c9008b9ed0b7b786";
      flake = false;
    };
    bluewallet = {
      url = "github:BlueWallet/BlueWallet/19fe79e00f60efa676c365dd4bfd5927f7c0afcd";
      flake = false;
    };
    libnunchuk = {
      url = "github:nunchuk-io/libnunchuk/00126edbf80fe2e6ba514c9436816707c476c410";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      bwk,
      bluewallet,
      libnunchuk,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      rev = self.shortRev or self.dirtyShortRev;
      bwkMitm = pkgs: pkgs.callPackage ./nix/bwk-mitm.nix { inherit bwk; };
      workspace = pkgs: pkgs.callPackage ./nix/workspace.nix { };
      benchElectrum = pkgs: pkgs.callPackage ./nix/electrum.nix { };
      benchBdk = pkgs: pkgs.callPackage ./nix/bdk.nix { };
      benchGdk = pkgs: pkgs.callPackage ./nix/gdk.nix { };
      sparrowRunner = pkgs: pkgs.callPackage ./nix/sparrow.nix { };
      benchBluewallet = pkgs: pkgs.callPackage ./nix/bluewallet.nix { inherit bluewallet; };
      benchNunchuk = pkgs: pkgs.callPackage ./nix/nunchuk.nix { inherit libnunchuk; };
      bench =
        pkgs:
        pkgs.callPackage ./nix/bench.nix {
          bwk-mitm = bwkMitm pkgs;
          workspace = workspace pkgs;
          bench-electrum = benchElectrum pkgs;
          bench-bdk = benchBdk pkgs;
          bench-gdk = benchGdk pkgs;
          sparrow-runner = sparrowRunner pkgs;
          bench-bluewallet = benchBluewallet pkgs;
          bench-nunchuk = benchNunchuk pkgs;
          inherit rev;
        };
    in
    {
      packages = forAllSystems (pkgs: {
        bwk-mitm = bwkMitm pkgs;
        workspace = workspace pkgs;
        bench-electrum = benchElectrum pkgs;
        bench-bdk = benchBdk pkgs;
        sparrow-runner = sparrowRunner pkgs;
        bench-bluewallet = benchBluewallet pkgs;
        bench-nunchuk = benchNunchuk pkgs;
        bench = bench pkgs;
        default = bench pkgs;
      });

      apps = forAllSystems (pkgs: {
        bench = {
          type = "app";
          program = "${bench pkgs}/bin/electrum-bench";
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            bitcoind
            electrs
            (bwkMitm pkgs)
            (benchElectrum pkgs)
            cargo
            rustc
            clippy
            rustfmt
            pkg-config
            openssl
          ];
          ELECTRUM_BENCH_REV = rev;
          # Runners built by cargo, for `cargo run -p orchestrator`.
          shellHook = ''
            export PATH="$PWD/target/debug:$PATH"
            export PATH="$PWD/bench-bdk/target/debug:$PATH"
          '';
        };
      });
    };
}
