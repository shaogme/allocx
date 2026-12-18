# allocx-lock release notes

## Unreleased

`RawMutex` uses two machine words instead of one. It keeps its LIFO wake
selection and permits barging. A queue maintenance gate protects waiter
links; `try_lock` can immediately fail when the gate is busy. Both parking
algorithms now report gate spin hints. Waits and wakes still take place
outside the gate. Recheck any embedded layout assumptions.

**Breaking behavior:** an unrecoverable parking error or detected queue/event
contradiction now terminates the whole process instead of spinning forever.
This includes unlock during guard drop. Pending writes, cleanup and destructors
are not guaranteed to run. Ordinary contention, interruptible waits and
allocation failures do not trigger this policy.

Linux and Android default to exit status 70, not SIGABRT. Windows uses native
fast fail. If a host needs a different nonzero Linux/Android status or a
best-effort diagnostic, install one static `FatalPolicy` at startup through
`allocx-lock` or `allocx-sync/parking-mutex`. There is no callback or
continue-after-failure mode. A regular in-process `FatalSlot` does not survive
exit. Only the audited little-endian 64-bit ABIs listed in the crate docs are
supported; in particular, Linux x32 is not the Linux x86_64 syscall ABI.
