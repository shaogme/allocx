#!/usr/bin/env bash
set -euo pipefail

report_path=${ALLOCX_NUMA_REPORT:-artifacts/numa-report.txt}
mkdir -p "$(dirname "$report_path")"
exec > >(tee "$report_path") 2>&1

report_exit_status() {
    status=$?
    trap - EXIT
    echo "exit_code=$status"
    exit "$status"
}
trap report_exit_status EXIT

echo "started_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "target=x86_64-unknown-linux-gnu"
echo "features=allocx-numa/placement-benchmark"
echo "execution_environment=${ALLOCX_NUMA_EXECUTION_ENV:-native-linux}"
echo "performance_scope=${ALLOCX_NUMA_PERFORMANCE_SCOPE:-host-observation}"
echo "qemu_accelerator=${ALLOCX_NUMA_QEMU_ACCELERATOR:-not-applicable}"
echo "layer=numa-placement-benchmark"
echo "runner_type=$(uname -srm)"
echo "os_kernel=$(uname -a)"
echo "nixpkgs_revision=${ALLOCX_NIXPKGS_REVISION:-unavailable}"
echo "nixpkgs_nar_hash=${ALLOCX_NIXPKGS_NAR_HASH:-unavailable}"
echo "rustc_version:"
rustc -Vv
echo "git_revision=$(git rev-parse --verify HEAD 2>/dev/null || printf 'uncommitted')"
echo "cpu_topology:"
lscpu
echo "process_numa_policy:"
numactl --show
grep -E 'Cpus_allowed_list|Mems_allowed_list' /proc/self/status
echo "numa_topology:"
numactl --hardware

node_ids=$(numactl --hardware | awk '$1 == "node" && $3 == "cpus:" { print $2 }' | sort -nu)
node_count=$(printf '%s\n' "$node_ids" | wc -l)
echo "numa_node_ids=$(printf '%s' "$node_ids" | tr '\n' ',')"
echo "numa_node_count=$node_count"
if [ "$node_count" -lt 2 ]; then
    echo "NUMA measurement requires at least two online nodes" >&2
    exit 1
fi

for reader_node in $(printf '%s\n' "$node_ids" | sort -rn); do
    reader_cpu=$(numactl --hardware | awk -v node="$reader_node" '$1 == "node" && $2 == node && $3 == "cpus:" { print $4; exit }')
    if [ -z "$reader_cpu" ]; then
        echo "node $reader_node has no CPU available for affinity" >&2
        exit 1
    fi
    for target_node in $node_ids; do
        if [ "$reader_node" = "$target_node" ]; then
            continue
        fi
        echo "measurement=remote-read reader_node=$reader_node reader_cpu=$reader_cpu target_node=$target_node"
        echo "command=numactl --physcpubind=$reader_cpu --membind=$target_node cargo bench --locked -p allocx-numa --bench placement -- --target-node $target_node --reader-node $reader_node"
        if numactl --physcpubind="$reader_cpu" --membind="$target_node" cargo bench --locked -p allocx-numa --bench placement -- \
            --target-node "$target_node" --reader-node "$reader_node"; then
            echo "command_exit_code=0"
        else
            status=$?
            echo "command_exit_code=$status"
            exit "$status"
        fi
    done
done
