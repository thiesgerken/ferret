{ pkgs }:
let
  inherit (pkgs.stdenv.hostPlatform) isDarwin system;
  binaries = builtins.fromJSON (builtins.readFile ./pg-search-binaries.json);
  binary = binaries.platforms.${system};
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "pg_search";
  inherit (binaries) version;
  src = pkgs.fetchurl {
    url = "https://github.com/paradedb/paradedb/releases/download/v${binaries.version}/${binary.asset}";
    # The macOS asset's name has an `@`, which store names don't allow.
    name = "pg_search-${binaries.version}-${system}";
    inherit (binary) hash;
  };
  # ParadeDB builds the macOS package for Homebrew's PostgreSQL. Its library links only system
  # libraries, so it needs no patching, and its install script (linking into Homebrew) never runs.
  nativeBuildInputs =
    if isDarwin then
      [ pkgs.xar pkgs.cpio ]
    else
      [ pkgs.dpkg pkgs.autoPatchelfHook ];
  buildInputs = pkgs.lib.optionals (!isDarwin) [ pkgs.stdenv.cc.cc.lib pkgs.openblas ];
  unpackPhase = ''
    runHook preUnpack
    mkdir source
    cd source
  ''
  + (
    if isDarwin then
      ''
        xar -xf "$src" Payload
        gunzip -c Payload | cpio -id --quiet
      ''
    else
      ''
        dpkg-deb --extract "$src" .
      ''
  )
  + ''
    runHook postUnpack
  '';
  dontBuild = true;
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/share/postgresql/extension" "$out/share/doc/pg_search"
  ''
  + (
    if isDarwin then
      ''
        install -Dm755 lib/postgresql/pg_search.dylib "$out/lib/pg_search.dylib"
        cp share/postgresql@18/extension/* "$out/share/postgresql/extension/"
        cp LICENSE "$out/share/doc/pg_search/"
      ''
    else
      ''
        install -Dm755 usr/lib/postgresql/18/lib/pg_search.so "$out/lib/pg_search.so"
        cp usr/share/postgresql/18/extension/* "$out/share/postgresql/extension/"
        cp usr/share/doc/postgresql-18-pg-search/{LICENSE,copyright} "$out/share/doc/pg_search/"
      ''
  )
  + ''
    runHook postInstall
  '';
  meta = {
    description = "ParadeDB search extension for PostgreSQL 18";
    homepage = "https://github.com/paradedb/paradedb";
    license = pkgs.lib.licenses.agpl3Only;
    platforms = [ "aarch64-linux" "x86_64-linux" "aarch64-darwin" ];
  };
}
