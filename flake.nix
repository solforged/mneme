{
  description = "mneme — pure-core spaced repetition and org-style task manager for OKF wikis with a Tern Surface Protocol TUI";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = nixpkgs.lib.importTOML ./Cargo.toml;
    in
    {
      # The CLI plus its Tern plugin under share/tern/plugins/mneme, so both
      # halves always ship from one revision.
      packages = forAllSystems (pkgs: rec {
        mneme = pkgs.rustPlatform.buildRustPackage {
          pname = "mneme";
          inherit (cargoToml.workspace.package) version;

          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./crates
              ./plugin
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          postInstall = ''
            mkdir -p "$out/share/tern/plugins"
            cp -r plugin/mneme "$out/share/tern/plugins/mneme"
          '';

          meta = {
            description = "Spaced repetition and org-style task manager for OKF wikis, with a Tern plugin";
            homepage = "https://github.com/solforged/mneme";
            license = pkgs.lib.licenses.mit;
            mainProgram = "mneme";
            platforms = pkgs.lib.platforms.unix;
          };
        };
        default = mneme;
      });
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.rustc
            pkgs.cargo
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
          ];

          env.RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });
    };
}
