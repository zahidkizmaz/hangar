# The default bay image: the base image plus single-user nix, rootless
# Docker, git and dev tools for pilot. The tools are only on pilot's PATH
# (/opt/hangar, through the profile hook): /bin stays busybox, so root
# never runs anything under the pilot-owned /nix.
{
  dockerTools,
  buildEnv,
  writeText,
  pkgs,
  pkgsStatic,
  base,
}:
let
  # moby's XFS tools bring python and icu; the bay's disk isn't XFS.
  docker = pkgs.docker.override { xfsprogs = pkgs.emptyDirectory; };
  tools = buildEnv {
    name = "hangar-dev";
    paths = with pkgs; [
      nix
      gitMinimal
      bashInteractive
      coreutils
      findutils
      gnugrep
      gnused
      gawk
      gnutar
      gzip
      xz
      less
      procps
      curl
      direnv
      nix-direnv
      file
      unzip
      gh
      uv
      gnumake
      just
      ripgrep
      fd
      jq
      yq-go
      ast-grep
      docker
      rootlesskit
      slirp4netns
      fuse-overlayfs
      iptables
    ];
  };
  nixConf = writeText "nix.conf" ''
    experimental-features = nix-command flakes
    sandbox = false
    build-users-group =
    # llm-agents.nix's binary cache, for agent CLIs in a bay's packages.
    extra-substituters = https://cache.numtide.com
    extra-trusted-public-keys = niks3.numtide.com-1:DTx8wZduET09hRmMtKdQDxNNthLQETkc/yaX7M4qK0g=
  '';
  # The proxy swaps in the real token; git only needs a placeholder.
  gitConfig = writeText "gitconfig" ''
    [credential "https://github.com"]
    	helper = "!f() { echo username=x-access-token; echo password=__placeholder__; }; f"
  '';
  direnvrc = writeText "direnvrc" ''
    source ${pkgs.nix-direnv}/share/nix-direnv/direnvrc
  '';
in
dockerTools.streamLayeredImage {
  name = "hangar-bay";
  fromImage = base;
  includeNixDB = true;
  extraCommands = ''
    mkdir -p opt usr/bin etc/nix etc/direnv nix/var/nix/profiles
    ln -s ${tools} opt/hangar
    cp ${nixConf} etc/nix/nix.conf
    cp ${gitConfig} etc/gitconfig
    cp ${direnvrc} etc/direnv/direnvrc
    echo 'pilot:100000:65536' >etc/subuid
    echo 'pilot:100000:65536' >etc/subgid
    chmod 0644 etc/nix/nix.conf etc/gitconfig etc/direnv/direnvrc etc/subuid etc/subgid
  '';
  # Static, so the setuid helpers load nothing from the pilot-owned store.
  fakeRootCommands = ''
    cp ${pkgsStatic.shadow}/bin/newuidmap ${pkgsStatic.shadow}/bin/newgidmap usr/bin/
    chown 0:0 usr/bin/newuidmap usr/bin/newgidmap
    chmod 4755 usr/bin/newuidmap usr/bin/newgidmap
    chown -R 1000:1000 nix
  '';
  config = {
    Env = [ "PATH=/bin:/sbin:/usr/bin:/usr/sbin" ];
    Labels."dev.hangar.features" = "packages,docker";
  };
}
