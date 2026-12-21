{
  description = "Compare how Electrum clients scan a wallet, measured through bwk-mitm";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/ddb397fda8b255035d717e1d2b9170f57a8edfc7";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            bitcoind
            electrs
            cargo
            rustc
            clippy
            rustfmt
            pkg-config
            openssl
          ];
        };
      });
    };
}
