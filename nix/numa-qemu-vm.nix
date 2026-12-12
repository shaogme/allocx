{ config, lib, pkgs, ... }:
{
  networking.hostName = "allocx-numa-qemu";
  system.stateVersion = "26.11";

  virtualisation.vmVariant = {
    programs.nix-ld.enable = true;

    systemd.services.allocx-numa-qemu = {
      description = "Run the allocx NUMA benchmark in the QEMU guest";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        NIX_LD = "/run/current-system/sw/share/nix-ld/lib/ld.so";
        NIX_LD_LIBRARY_PATH = "/run/current-system/sw/share/nix-ld/lib";
        PATH = lib.mkForce (lib.makeBinPath (config.systemd.defaultPath ++ (with pkgs; [
          bash
          coreutils
          curl
          gcc
          gawk
          git
          gnumake
          numactl
          rustup
          util-linux
        ])));
      };
      serviceConfig = {
        Type = "oneshot";
        TimeoutStartSec = "infinity";
      };
      script = ''
        set -Eeuo pipefail
        exec > >(tee /mnt/numa-results/vm.log) 2>&1
        finish() {
          status=$?
          trap - EXIT
          printf '%s\n' "$status" > /mnt/numa-results/exit-code
          sync
          systemctl poweroff
        }
        trap finish EXIT

        toolchain=$(cat /mnt/numa-results/toolchain)
        if [[ ! "$toolchain" =~ ^[A-Za-z0-9._-]+$ ]]; then
          echo "invalid Rust toolchain name: $toolchain" >&2
          exit 2
        fi

        export RUSTUP_HOME=/var/lib/allocx/rustup
        export CARGO_HOME=/var/lib/allocx/cargo
        export CARGO_TARGET_DIR=/tmp/allocx-target
        mkdir -p "$RUSTUP_HOME" "$CARGO_HOME"
        rustup toolchain install "$toolchain" --profile minimal --no-self-update
        toolchain_bin=$(dirname "$(rustup which --toolchain "$toolchain" rustc)")
        export PATH="$toolchain_bin:$PATH"
        rustc --version --verbose
        cargo --version
        cd /mnt/allocx-source
        export ALLOCX_NUMA_REPORT=/mnt/numa-results/numa-report.txt
        export ALLOCX_NUMA_EXECUTION_ENV=qemu-virtual-numa
        export ALLOCX_NUMA_PERFORMANCE_SCOPE=guest-only-no-physical-locality-claim
        export ALLOCX_NUMA_QEMU_ACCELERATOR=$(cat /mnt/numa-results/qemu-accelerator)
        export ALLOCX_NIXPKGS_REVISION=$(cat /mnt/numa-results/nixpkgs-revision)
        export ALLOCX_NIXPKGS_NAR_HASH=$(cat /mnt/numa-results/nixpkgs-nar-hash)
        scripts/measure-numa.sh
      '';
    };

    virtualisation = {
      cores = 2;
      diskImage = null;
      graphics = false;
      memorySize = 2048;
      mountHostNixStore = false;
      qemu.enableSharedMemory = false;
      sharedDirectories = lib.mkForce { };
      qemu.options = [
        "-object memory-backend-memfd,id=ram0,size=1024M,share=on"
        "-object memory-backend-memfd,id=ram1,size=1024M,share=on"
        "-numa node,nodeid=0,cpus=0,memdev=ram0"
        "-numa node,nodeid=1,cpus=1,memdev=ram1"
        ''-virtfs local,path="''${ALLOCX_NUMA_WORKSPACE:-/workspace}",mount_tag=allocx-source,security_model=none,readonly=on''
        ''-virtfs local,path="''${ALLOCX_NUMA_RESULTS:?}",mount_tag=numa-results,security_model=none''
      ];
      useNixStoreImage = true;
      fileSystems = {
        "/mnt/allocx-source" = {
          device = "allocx-source";
          fsType = "9p";
          neededForBoot = true;
          options = [
            "trans=virtio"
            "version=9p2000.L"
            "msize=16384"
            "ro"
            "x-systemd.requires=modprobe@9pnet_virtio.service"
          ];
        };
        "/mnt/numa-results" = {
          device = "numa-results";
          fsType = "9p";
          neededForBoot = true;
          options = [
            "trans=virtio"
            "version=9p2000.L"
            "msize=16384"
            "x-systemd.requires=modprobe@9pnet_virtio.service"
          ];
        };
      };
      writableStore = false;
    };
  };
}
