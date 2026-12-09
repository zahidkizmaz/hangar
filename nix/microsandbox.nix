# microsandbox's official release binaries.
{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  makeWrapper,
  libcap_ng,
}:
let
  # Renovate bumps the version; update the three hashes in the same PR.
  version = "0.7.16";

  releases = {
    aarch64-darwin = {
      asset = "darwin-aarch64";
      hash = "sha256-uTQd98yaGX+xeIxbPdezLPcDZhX38aD30xaF/Z44WtE=";
    };
    x86_64-linux = {
      asset = "linux-x86_64";
      hash = "sha256-HwnscFe/zMtw4XE+thBh8V+nWbReFHdZ6wswqn9cs70=";
    };
    aarch64-linux = {
      asset = "linux-aarch64";
      hash = "sha256-R+LjI48x2RTroqfnzjKISNpGc6FFfvIiL3FYn+Hab4M=";
    };
  };

  release =
    releases.${stdenv.hostPlatform.system}
      or (throw "microsandbox: unsupported system ${stdenv.hostPlatform.system}");
in
stdenv.mkDerivation {
  pname = "microsandbox";
  inherit version;

  src = fetchurl {
    name = "microsandbox-${version}-${release.asset}.tar.gz";
    url = "https://github.com/superradcompany/microsandbox/releases/download/v${version}/microsandbox-${release.asset}.tar.gz";
    inherit (release) hash;
  };

  sourceRoot = ".";

  nativeBuildInputs = [ makeWrapper ] ++ lib.optional stdenv.hostPlatform.isLinux autoPatchelfHook;

  buildInputs = lib.optionals stdenv.hostPlatform.isLinux [
    libcap_ng
    stdenv.cc.cc.lib
  ];

  # Patching the binary would void the signature that carries the
  # hypervisor entitlement, and macOS kills it at launch.
  dontFixup = stdenv.hostPlatform.isDarwin;

  # msb loads libkrunfw from beside its own binary.
  installPhase = ''
    runHook preInstall
    mkdir -p $out/libexec $out/bin
    cp msb libkrunfw.* $out/libexec/
    makeWrapper $out/libexec/msb $out/bin/msb
    runHook postInstall
  '';

  meta = {
    description = "Local-first microVM runtime for untrusted workloads";
    homepage = "https://microsandbox.dev";
    license = lib.licenses.asl20;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    platforms = lib.attrNames releases;
    mainProgram = "msb";
  };
}
