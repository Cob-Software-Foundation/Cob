# Crash reporting

Cob can report its own crashes. It is **off the hook unless you say yes**: the
default is to ask, and `COB_CRASH_REPORTS=off` turns it off completely.

## How it works

`cob` (`cob_interp`) never writes a dump and never touches the network. When it
dies from a fatal signal (SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT), an unhandled
Windows exception, or a Rust panic, a tiny hook starts the separate program
**`cob_crash`** (it must sit in the same folder as `cob`) and waits for it. Then
`cob` ends exactly as it would have without the hook: the same signal or exit code,
the same output.

`cob_crash` runs as a healthy process, so it can do the risky work safely:

1. write a `.dmp` about the crashed process into the crash folder,
2. ask you whether to send it (unless you chose `on`),
3. upload it over https, and delete it after a 2xx answer.

If it cannot send (no network, server error), the dump stays, the attempt is
counted, and it is retried on the next crash or with `cob_crash --upload-pending`.
Dumps older than 14 days, bigger than 64 MiB, or that failed 5 times are deleted;
at most 10 are kept.

Without `cob_crash` next to `cob` (for example the embeddable package) nothing is
installed and `cob` behaves exactly as before.

## Settings (environment variables)

| Variable | Values | Default |
|---|---|---|
| `COB_CRASH_REPORTS` | `off` (never), `ask` (ask on a terminal; without one keep the dump, send nothing), `on` (send without asking) | `ask` |
| `COB_CRASH_URL` | where to POST | `https://api.pixel-pulse.dev/v1/crashs` |
| `COB_CRASH_DIR` | where dumps wait | `~/.cache/cob/crashes` (Linux), `~/Library/Caches/Cob/crashes` (macOS), `%LOCALAPPDATA%\Cob\crashes` (Windows) |
| `COB_CRASH_TIMEOUT` | seconds `cob` waits for `cob_crash` (5-600), question and upload included | `90` |

Only `https://` URLs are accepted; plain `http://` works only for `localhost` /
`127.0.0.1` (for testing).

## What is in a dump

* **Linux / macOS:** a minidump container with the system info, the exception (signal,
  code, fault address), the thread ids, the loaded modules and the command line,
  the raw CPU context in a Cob extension stream, and for a panic its message and
  backtrace. **No program memory** -- no variables, no SQLite contents, no heap. macOS has no
  `/proc`, so there it holds only the system info, the exception and the Cob streams.
  The registers are stored raw, not as the standard CONTEXT record, so a generic
  stack-walker reads modules and the exception but cannot unwind the stack.
* **Windows:** a real minidump from dbghelp (`MiniDumpWriteDump`): threads and their
  stacks, modules, the exception. **No heap.**

The command line and module paths can contain your user name and file names.

## The upload (for whoever runs the API)

```
POST /v1/crashs
Content-Type: multipart/form-data
User-Agent: cob_crash/<version>

dump      the .dmp file (application/octet-stream)
product   "cob"
version   the Cob version, e.g. "1.0.0"
os, arch  e.g. "linux", "x86_64"
kind      "signal" | "exception" | "panic"
crash_id  e.g. "cob-67f3a1c2-4242"
note      first line of a panic message (<= 300 chars), otherwise empty
```

Any 2xx answer means "stored"; anything else is retried later. There is no
authentication header; if the API needs one it must be added to `cob_crash`.

## Symbols

A dump holds addresses, not names. Each release has a `cob-<platform>-symbols.zip`
(Linux and Windows: `<name>.debug`, macOS: `<name>.dSYM`) with the debug symbols
split out of the shipped programs; use the archive of the same release and platform
to turn a dump's addresses into function names and source lines. `cob_interp.*`
belongs to `cob`. The programs in the normal zips are stripped and link to their
`.debug` file, so a debugger finds it if it sits next to them.

## Manual use

```sh
cob_crash --upload-pending     # send (or, if you answer n, discard) saved reports
cob_crash --version
```

## Testing it

```sh
make test      # tools/tests/crash.sh: a C extension that dereferences NULL crashes
               # cob_interp; a local mock API receives the dump
```
