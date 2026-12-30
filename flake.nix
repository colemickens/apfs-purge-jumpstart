{
  description = "APFS Jumpstart inspection and offline removal for macOS";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  outputs = { nixpkgs, ... }:
    let
      eachSystem = nixpkgs.lib.genAttrs [ "aarch64-darwin" "x86_64-darwin" ];
      package = pkgs: pkgs.rustPlatform.buildRustPackage {
        pname = "apfs-purge-jumpstart";
        version = "0.1.0";
        src = pkgs.lib.fileset.toSource {
          root = ./.;
          fileset = pkgs.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        meta.mainProgram = "apfs-purge-jumpstart";
      };
    in {
      packages = eachSystem (system: { default = package nixpkgs.legacyPackages.${system}; });
      checks = eachSystem (system: { build = package nixpkgs.legacyPackages.${system}; });
      devShells = eachSystem (system:
        let pkgs = nixpkgs.legacyPackages.${system}; in {
          default = pkgs.mkShell {
            packages = with pkgs; [ rustc cargo clippy rustfmt ];
          };
        });
    };
}
