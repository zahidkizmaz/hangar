# The base bay image: only the guest contract (docs/configuration.md).
# Static busybox, CA certificates and root in /etc/passwd, all real
# root-owned files: no /nix, so nothing in it is pilot's to change.
{
  dockerTools,
  pkgsStatic,
  cacert,
  removeReferencesTo,
  writeText,
}:
let
  profile = writeText "profile" ''
    export PATH=/bin:/sbin:/usr/bin:/usr/sbin
    for f in /etc/profile.d/*.sh; do
      if [ -r "$f" ]; then . "$f"; fi
    done
    unset f
  '';
in
dockerTools.buildLayeredImage {
  name = "hangar-bay-base";
  # Plain tar: CI pushes it as is, and the dev image builds on it.
  compressor = "none";
  extraCommands = ''
    mkdir -p bin sbin usr/bin usr/sbin etc/ssl/certs etc/profile.d root tmp \
      home/pilot var/lib
    cp ${pkgsStatic.busybox}/bin/busybox bin/busybox
    # It names its own store path, which would pull /nix into the image.
    chmod u+w bin/busybox
    ${removeReferencesTo}/bin/remove-references-to -t ${pkgsStatic.busybox} bin/busybox
    for applet in ${pkgsStatic.busybox}/bin/*; do
      name=''${applet##*/}
      [ "$name" = busybox ] || ln -s busybox "bin/$name"
    done
    ln -s ../../bin/busybox usr/bin/env
    cp ${cacert}/etc/ssl/certs/ca-bundle.crt etc/ssl/certs/ca-certificates.crt
    echo 'root:x:0:0:root:/root:/bin/sh' >etc/passwd
    echo 'root:x:0:' >etc/group
    cp ${profile} etc/profile
    chmod 0644 etc/profile etc/ssl/certs/ca-certificates.crt
    chmod 0700 root
    chmod 1777 tmp
  '';
  config = {
    Env = [ "PATH=/bin:/sbin:/usr/bin:/usr/sbin" ];
    Labels."dev.hangar.features" = "";
  };
}
