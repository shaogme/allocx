{
  description = "allocx cross-platform testing tools";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      aarch64 = pkgs.pkgsCross.aarch64-multiplatform;
      mingw = pkgs.pkgsCross.mingw-msvcrt-x86_64;
      mingwPthreads = pkgs.runCommand "mingw-rust-pthreads" { } ''
        mkdir -p "$out/lib"
        cp "${mingw.windows.pthreads}/lib/libpthread.a" "$out/lib/"
      '';
      numaVm = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [ ./nix/numa-qemu-vm.nix ];
      };
    in {
      nixosConfigurations.numa-qemu = numaVm;

      packages.${system}.numa-qemu-vm = numaVm.config.system.build.vm;

      devShells.${system} = {
        default = pkgs.mkShell {
          packages = [
            pkgs.binutils
            pkgs.jq
            pkgs.qemu
            pkgs.rustup
            pkgs.wineWow64Packages.stable
            pkgs.llvmPackages.llvm
            aarch64.stdenv.cc
            mingw.stdenv.cc
          ];

          shellHook = ''
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="${aarch64.stdenv.cc}/bin/aarch64-unknown-linux-gnu-gcc"
            export ALLOCX_AARCH64_SYSROOT="${aarch64.glibc}/"
            export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="$PWD/scripts/runners/qemu-aarch64.sh"
            export ALLOCX_MINGW_LINKER="${mingw.stdenv.cc}/bin/x86_64-w64-mingw32-gcc"
            export ALLOCX_MINGW_PTHREADS_LIB="${mingwPthreads}/lib"
            export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$PWD/scripts/runners/mingw-linker.sh"
            export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER="$PWD/scripts/runners/wine.sh"
            export ALLOCX_NM="${pkgs.llvmPackages.llvm}/bin/llvm-nm"
            export ALLOCX_NIXPKGS_REVISION="${nixpkgs.rev}"
            export ALLOCX_NIXPKGS_NAR_HASH="$(jq -r '.nodes.nixpkgs.locked.narHash' "$PWD/flake.lock")"
          '';
        };

        numa-hardware = pkgs.mkShell {
          packages = [
            pkgs.coreutils
            pkgs.gawk
            pkgs.python312
            pkgs.jq
            pkgs.util-linux
          ];

          shellHook = ''
            export ALLOCX_NIXPKGS_REVISION="${nixpkgs.rev}"
            export ALLOCX_NIXPKGS_NAR_HASH="$(jq -r '.nodes.nixpkgs.locked.narHash' "$PWD/flake.lock")"
          '';
        };
      };
    };
}
