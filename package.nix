{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "uberstat";
  version = "0.5.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.lock
      ./Cargo.toml
      ./LICENSE
      ./src
    ];
  };
  cargoHash = "sha256-H4QT6f/6xnVpcqdn10aXfMXex/35+/WFXZCs1YbigOE=";

  meta = {
    description = "Fast, Jujutsu-first workspace status dashboard";
    homepage = "https://github.com/shardulbee/uberstat";
    license = lib.licenses.mit;
    mainProgram = "uberstat";
  };
}
