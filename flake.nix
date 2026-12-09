{
  description = "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/81aaf405385a4a2b475fa9983647adf5e057f87b";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs:
        let
          cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
          ext = if pkgs.stdenv.isDarwin then "dylib" else "so";
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "lumos";
            version = cargoToml.package.version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            doCheck = true;
            checkPhase = ''
              runHook preCheck
              cargo test --lib --locked
              runHook postCheck
            '';

            installPhase = ''
              runHook preInstall
              install -Dm755 "target/"*"/release/liblumos.${ext}" "$out/lib/lumos/lumos.so"
              install -Dm644 share/lumos.bash "$out/share/lumos/lumos.bash"
              install -Dm644 LICENSE "$out/share/licenses/lumos/LICENSE"
              runHook postInstall
            '';

            meta = with pkgs.lib; {
              description = cargoToml.package.description;
              homepage = "https://github.com/christian-deleon/lumos";
              license = licenses.mit;
              platforms = platforms.unix;
            };
          };
          lumos = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        });
    };
}
