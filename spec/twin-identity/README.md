# A program's own location

Umbra runs a program from a signed copy, its twin. This model checks what the
program is told about its own location, and what it finds beside that location,
when several launches use one twin cache. `check.sh` runs it; each row of
`expectations.tsv` names a configuration and its expected result. `sites.json`
maps every action to the functions it stands for.

## Layers

- Native: `p/app` has a sibling, `q/app` has the same bytes and its own sibling,
  and `l/app` is a symlink to `p/app`.
- Umbra: slots 1 and 2 are the first programs of two runs that share the cache.
  Slot 3 is a sibling they start. A first program goes through the sandbox helper,
  whose own exec names the twin. A launch opens the program, looks in the cache,
  publishes a twin and its record if there is none, and stops before the loader
  runs.

Each native rule was measured with a check program on macOS 27.2, without Umbra:

| Rule | Measured |
| --- | --- |
| `NativeOwn` | `_NSGetExecutablePath`, `KERN_PROCARGS2` and the main bundle keep the spelling given to exec, links included |
| `NativeLoaded` | Image 0, `dladdr`, `@executable_path` and `@loader_path` use the resolved file |
| `Now` | `proc_pidpath` names the resolved file. It follows a rename and keeps the old path when another file takes the name. After a removal it answers ENOENT, until another file has the last name |
| `NativeSibling` | A symlinked program finds the files beside the real one. Programs with equal bytes in two folders each find their own |
| `NativeLibrary` | The loader reads the library as it is when it looks: changed bytes are seen, a removed one is missing |
| `HeldName` | `F_GETPATH` on an open file follows a rename, and still gives the old name after removal |
| `Move` | The kernel ends a program whose file is renamed, removed or replaced between its exec and its loader's start |
| `Long` | An exec path of up to 1023 bytes starts, and its spelling is kept |

A question about the running file takes several steps: it is asked, the kernel
checks it, Umbra reads the held file's name and then whether that file is gone,
and it may ask the run. The file, the run's view and the process can all change
in between. An answer is right if it was true at some moment of the call. Umbra
answers for the process that has the number when the kernel's call returns, since
that is the one the kernel looked at last. "No such file" is only said of a
process that still runs the program it was asked about. Otherwise the run ends by
name.

## Properties

- `PathsAsNative`: every path answer is the native one.
- `SiblingAsNative`: the sibling found is the one beside the original.
- `LibraryAsNative`: no program gets a library that its run does not see.
- `NoChain`: no twin is made from a twin.
- `InUseKept`: a twin that a program runs from is never replaced.
- `OneIdentity`: a program is named after the file whose bytes it runs.
- `ReleasedAtEnd`: the held file goes with its process.
- `RefusedForCause`: a run ends by name only after its cause occurred. The cause
  is recorded when it happens, not read from the configuration.
- `Settled`: every launch comes to run, or its run has ended.
- `QuestionsEnd`: every question is answered, or its run has ended. For a question
  without a reply this rests on the assumption below.

## Assumption

The supervisor calls the platform again after a question, also when the run's reply
did not come. `TimeUp` stands for the check that the platform then makes of the 10
seconds. The code does not guarantee that call: the supervisor looks the file up in
storage within the same call, and nothing checks the time while a storage request is
outstanding. So the model does not show that a lookup which never returns is ended.

## Configurations

`original-path` is the design. The other `original-path-*` rows start from other
programs or from damaged cache folders, or add changes during a question,
process ends with reused numbers, changed libraries, a run that never replies, or
a program that is named like another program's record.
`as-built-*` keep the behavior before the change: the sibling is missing, the
paths name the twin, a changed library is the host's, and a second run replaces a
twin in use. No chain of twins was possible before: `as-built-no-chain` shows it,
and `as-built-no-self-check` shows which check prevents it.

`links-beside-twin` puts links to the original's files beside the twin. It finds
the sibling of a single program, but `-paths` shows the wrong path answers and
`-same-bytes` shows the other program's sibling.

Each other configuration removes one safeguard:

| Configuration | Removed | Shown |
| --- | --- | --- |
| `string-only` | The loader's file entry is put back | wrong path |
| `after-loader` | Strings are put back before the loader reads them | wrong path |
| `original-per-twin` | The original belongs to the launch, not the twin | wrong path |
| `no-handoff` | The helper's exec is matched with its launch | wrong path |
| `helper-unchecked` | The helper must exec exactly the prepared program | bytes and name differ |
| `no-room` | The exec string has room for the original | wrong path |
| `entry-read-short` | A startup entry is read whole, with its name | needless end |
| `kernel-answers` | Umbra answers for the running file | wrong path |
| `kernel-from-string` | The answer follows a rename | wrong path |
| `held-name-unchecked` | After its name is read, the held file is checked for removal | wrong path |
| `name-checked-not-file` | The check looks at the file, not at whether the name exists | wrong path |
| `run-not-asked` | The run is asked whether it still sees the file | wrong path |
| `run-asked-first` | The kernel refuses a bad question before the run is asked | needless end |
| `answer-for-the-process-at-entry` | The answer is for the process that has the number at the return | wrong path |
| `gone-after-a-move` | "No such file" needs a process that still runs the program | wrong path |
| `answers-from-main` | Questions before `main` are answered too | wrong path |
| `reply-without-deadline` | The time for the run's reply is checked when the supervisor calls again (see the assumption) | wait without end |
| `forked-child-forgets` | A forked child keeps the record | wrong path |
| `record-before-exec` | A failed exec leaves the record alone | wrong path |
| `missing-entry-silent` | A missing startup entry ends the run | wrong path |
| `two-looks-at-the-name` | One open file is hashed, copied and named | bytes and name differ |
| `file-held-after-end` | The held file is closed when its process ends | file still held |
| `library-not-asked` | The run is asked about a library before it loads | wrong library |
| `library-asked-only-later` | It is also asked before `main` | wrong library |
| `library-skipped-by-prefix` | A library is skipped only if its own name and what it leads to are the system's | wrong library |
| `records-beside-programs` | Records are kept where no program can have their name | replacement |
| `publishes-over` | Publishing only takes a free name | replacement |
| `other-bytes-over` | Other bytes under the name are kept | replacement |
| `other-bytes-refused` | A second folder is used for them | needless end |
| `loser-waits` | No launch waits for another launch's record | wait without end |

## Not modelled

- Resource folders use the same lookup as the sibling.
- The order of loaded images and the path of a mapped region are single answers.
- Calls by several threads at once. Each has its own stopped call and its own answer.
- One outside change or one change by the run to the original, not both together.
- An initializer that reads another file the run changed before the program starts.
- An initializer that never finishes. In a routed run the limit on a program's setup ends the run by name.
- A question that begins between an exec in the kernel and its stop. Umbra then answers for the new program (`runs`).
- A storage lookup that never returns, see the assumption.
- How the loader's calls are found, and a library name that begins at an open folder.
- A library name without a full path in a routed run. A relative name that contains a slash ends the run. A plain name is looked up in the run's working folder, which Umbra finds by identity. The model has only the answer about the full name.
- The second name that the data volume gives a file. The supervisor asks about both. A file that the run removed under one of them is missing, and a file of the run under the other name counts as changed. The model has one name for each file.
- A name that leads to a device, a pipe or a socket. An unchanged one is left to the loader.
- Mounted runs. Their programs are told the twin's path.
- A library name that leads to no file. The loader refuses it by itself.
- The steps by which the loader follows a link. The model has one look at a library. Umbra stops at each `stat` and `open` of the loader that its search finds.
- A launch and a question go on by themselves; no other fairness is assumed.
