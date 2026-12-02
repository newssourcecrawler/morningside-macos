# Morningside macOS Free

Morningside is a local command-line tool for running
trusted executables on selected historical records.

Select records, run a tool, inspect its output,
and retain or discard the result.

Free for personal and commercial use.

## Requirements

- Apple silicon Mac
- macOS with /usr/bin/sandbox-exec
- Verified on macOS 27.2.1

No Docker, virtual machine, cloud account or Rust
installation is required to run the supplied binaries.

## Components

- Morningside Seatbelt 0.0.4
- Turtle 0.0.1

## Installation

    brew install newssourcecrawler/tap/morningside

## Quickstart

Open Terminal and run:

    ms="$(command -v morningside)"
    turtle="$(command -v morningside-turtle)"
    scratch=$(/usr/bin/mktemp -d /private/tmp/ms-work.XXXXXX)
    world="$scratch/world"
    "$turtle" init --dir "$world"
    "$turtle" append --dir "$world" --record '19'
    "$turtle" append --dir "$world" --record '23'
    "$ms" work "$world" "$turtle"

At the work> prompt, enter:

    history
    tool /usr/bin/wc
    assign 1 2
    compute -c csn-1 csn-2

The preview reports four input bytes.

Enter retain to keep the result, or quit to discard it.
After retaining, enter quit and retrieve the record:

    "$turtle" tail --dir "$world" --csn 3 --raw

## Limitations

This preview is ad hoc signed and is not notarized by Apple.
Compatibility with macOS security checks on other Macs
has not yet been verified.

Use trusted tools only.

Worker output must be nonempty UTF-8 without NUL bytes
and must not exceed 64 KiB.

Use a caller-controlled world with a single-file BLAKE3
ledger. Serialize concurrent writers. Canonical world
paths must fit the 96-byte ASCII identifier limit.

Apple has deprecated sandbox-exec. Network and IPC
isolation remain unverified. Execution deadlines,
CPU and memory quotas, and process-tree cleanup
are not provided.

## Source and licensing

The published Morningside launcher source is MIT licensed.

The compiled executable is free to download and use.
Its embedded COPR component remains proprietary.
A complete source build requires this private component.

Turtle retains its MIT OR Apache-2.0 licensing.

See the accompanying license and third-party notice files.

Copyright (c) 2026 NSC Labs.
