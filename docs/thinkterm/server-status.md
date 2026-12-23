# Server Status on the phone

A connected computer's menu on the phone (the dots beside its name, where
Disconnect is) opens Server Status, and so does the row under Live Overview in a
terminal's sidebar, for the computer whose Space it shows: what the computer is
doing, every three, five or seven seconds, on cards: the processors (each core
split into user, system, steal, I/O wait and nice time), the load over the last
hour, memory and swap, the network with the main interface's address, the disks
and how full they are, NVIDIA GPUs (use, memory, fan, temperature, power and the
programs on them, and bars of each one's use rising and its memory falling, as
the network's are, over the same few minutes) and temperature sensors where the
computer has them, and a table of its busiest programs with who runs them. The
default refresh interval is five seconds. It works on Linux, macOS and Windows
computers. Settings › Connection turns the menu item and the sidebar row off. A
tap on a card's title folds it to that title and one figure (the processor's
use, the network's rates), and the next opens it; the program table starts
folded. What is folded is kept for every computer.

The page follows its own width. From 760 points (dp on Android) on (an iPad, a
tablet, a phone on its side) the cards stand in two columns, the processors,
their load and the GPUs on the left, memory, network, disks and temperatures on
the right, with the program table under both; it grows to 1,100 wide, one column
to 720. A program table at least 560 wide gives the user's name more room and
adds each program's share of the memory. On an iPad the page fills the window,
from the sidebar and from the menu, rather than staying in the menu's sheet.

## How it reads the computer

Nothing is installed on the computer, and nothing new listens there. The phone
opens one more channel on the SSH session its terminal already uses, as it does
for uploads and tab icons, and runs a read-only `/bin/sh` script on it; on a
Windows computer, which has no `/bin/sh`, its ThinkTerm is run instead. Either
prints what the system's own files and tools say:

- Linux: `/proc/stat`, `/proc/meminfo`, `/proc/net/dev`, `/proc/diskstats`,
  `/proc/loadavg`, `/proc/uptime`, `/sys/class/hwmon`, `/etc/os-release`,
  `ip -o -4 addr`, `df -kPl`, and `nvidia-smi` where it is installed. In a
  container, its cgroup's memory limit and use stand for the machine's, and the
  page says it is a container.
- macOS: `sysctl`, `vm_stat`, `netstat -ibn`, `iostat`, `ifconfig`, `df -kPl`.
- Windows: `thinkterm host stats` (`wezterm/src/host/status.rs`) asks the
  system's own calls, and `nvidia-smi` where it is installed, and prints the
  answers in the words of the Linux files above. Interfaces that are not network
  cards (a VPN's, a virtual switch's) are listed but not counted in the rate, as
  what goes through them goes through a card too. See
  [Windows computers as hosts](windows-hosts.md).

The phone works out the rates and keeps the charts (`thinkterm-mobile/src/monitor.rs`).
The script is one line of plain `sh` and `awk`, so it runs the same whatever the
login shell is, and on busybox too (whose `df` has no `-l`: there every file
system on a device is listed, network ones included).

The process table runs a second script at the selected refresh interval while the
page is open and the table is unfolded, or its full list is shown. The table
starts folded, so a computer is not asked for its programs until someone looks.
On Linux it reads `/proc/<pid>/stat` and works out each program's
share of a processor since the sample before, and who runs it from the owner of
`/proc/<pid>` and `/etc/passwd`; on macOS it asks `ps`; on Windows it is
`thinkterm host processes`. On a machine of several hundred programs one sample
costs the script some tens of milliseconds of processor time. Only the 30
busiest programs by processor and the 30 largest by memory are sent; a search
keeps the same limit among the programs whose names match. A search is passed to
the script as an argument, without backslashes or single quotes, and to `awk` in
its environment, never as code; to a Windows computer it goes in hex.

## What runs, and for how long

Nothing runs on the computer unless the page is on screen. On a Windows computer
its ThinkTerm's command keeps to the same rules as the script:

- Opening the page starts the script; leaving it, or the app leaving the screen,
  closes its channel, and the script ends at its next write.
- Each run of the script ends by itself after about a minute, and the phone
  starts the next while the page is still open. A phone that vanishes without a
  word (no network, a crash) leaves the script running a minute at most, however
  long the SSH server takes to notice.
- The phone shows a retry button if a script fails, returns an oversized
  sample, or goes 30 seconds without finishing a sample. A login banner
  from a forced command does not count as a sample.
- The connection dropping shows as disconnected; the page picks up again when it
  is back.

The rate charts and the GPUs' bars reach back about 90 samples (5 minutes at
most), the load chart an hour at a point every ten seconds; all are forgotten
when the page closes. A GPU's bars go by the card's id, so a card that drops out
of the list takes its bars with it and the others keep theirs. Nothing is saved,
synced or sent anywhere else.

## Privacy

Programs are shown by name (`/proc/<pid>/stat`'s, `ps -c`'s, their file's on
Windows, or the last part of the path `nvidia-smi` gives, cut on the computer),
never with their arguments or environment. File systems are shown by where they
are mounted. Everything goes over the same encrypted SSH session as the
terminal, with the same login's rights: neither the scripts nor the command
need administrator rights, and they change nothing.

## What it does not do

- On Windows: the load, nice, I/O wait and steal time, which it does not count;
  temperatures, which need administrator rights; and how much of a GPU's memory
  a program has, which the driver does not say. Who runs a program is shown where
  the login may ask.
- Per-core use and temperatures on macOS, which need administrator rights.
- Docker containers, alerts, and history kept while the page is closed.
