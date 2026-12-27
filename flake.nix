{
  description = "instbench: count the instructions and cycles a benchmark spends, and gate changes on them";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f nixpkgs.legacyPackages.${s});
      package = pkgs: pkgs.rustPlatform.buildRustPackage {
        pname = "instbench";
        version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
        src = pkgs.lib.cleanSource ./.;
        cargoLock.lockFile = ./Cargo.lock;
        # The compare test makes a git repository; tests that need hardware
        # counters or valgrind skip themselves in the build sandbox.
        nativeCheckInputs = [ pkgs.git ];
        meta = {
          description = "Count the instructions and cycles a benchmark spends, and gate changes on them";
          license = pkgs.lib.licenses.mit;
          mainProgram = "instbench";
          platforms = pkgs.lib.platforms.linux;
        };
      };
    in
    {
      packages = forAll (pkgs: rec {
        instbench = package pkgs;
        # With valgrind on its PATH, for --backend valgrind.
        full = pkgs.symlinkJoin {
          name = "instbench-full-${instbench.version}";
          paths = [ instbench ];
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postBuild = ''
            wrapProgram $out/bin/instbench --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.valgrind ]}
          '';
          inherit (instbench) meta;
        };
        default = instbench;
      });

      overlays.default = final: _prev: {
        instbench = package final;
      };

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer git valgrind perf ];
        };
      });
    };
}
