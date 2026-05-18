{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      harness = pkgs.rustPlatform.buildRustPackage {
        pname = "harness";
        version = "0.1.0";

        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = [ pkgs.makeWrapper ];

        postInstall = ''
          mkdir -p $out/share/harness
          cp -r ${./skills} $out/share/harness/skills
          wrapProgram $out/bin/harness \
            --set-default HARNESS_SKILLS_DIR $out/share/harness/skills
        '';

        meta = {
          description = "Nix-first AI coding TUI";
          mainProgram = "harness";
        };
      };
    in {
      packages.${system} = {
        default = harness;
        harness = harness;
      };

      apps.${system}.default = {
        type = "app";
        program = "${harness}/bin/harness";
      };

      devShells.${system}.default = pkgs.mkShell {
        buildInputs = with pkgs; [
          rustc
          cargo
          rustfmt
          clippy
        ];

      };
    };
}
