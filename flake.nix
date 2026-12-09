{
  description = "Native Bash 5+ line-editor plugin with ghost autosuggestions, syntax highlighting, and inline fuzzy pickers";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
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
            pname = "lumn";
            version = cargoToml.package.version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            doCheck = false;

            installPhase = ''
              runHook preInstall
              install -Dm755 "target/"*"/release/liblumn.${ext}" "$out/lib/lumn/lumn.so"
              install -Dm644 share/lumn.bash "$out/share/lumn/lumn.bash"
              install -Dm644 LICENSE "$out/share/licenses/lumn/LICENSE"
              runHook postInstall
            '';

            meta = with pkgs.lib; {
              description = cargoToml.package.description;
              homepage = "https://github.com/christian-deleon/lumn";
              license = licenses.mit;
              platforms = platforms.unix;
            };
          };
          lumn = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        });
    };
}
