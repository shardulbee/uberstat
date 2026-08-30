{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "uberstat";
  version = "0.4.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.lock
      ./Cargo.toml
      ./LICENSE
      ./src
    ];
  };
  cargoHash = "sha256-j6gp2e3leC9RhSl7jn+Ywaw4aGTr+1q+peYWqGy6VIM=";

  meta = {
    description = "Fast, Jujutsu-first workspace status dashboard";
    homepage = "https://github.com/shardulbee/uberstat";
    license = lib.licenses.mit;
    mainProgram = "uberstat";
  };
}
