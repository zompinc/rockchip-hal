# A call from the PC

Tests `dram-call-bridge` with no phone and no call. Windows sees the board as a USB headset, "Call Recorder": the PC plays a 1 kHz tone into it and records its microphone, which makes the board record a call. The tone comes back in the recording's right channel, so every break in it is audio the bridge lost or corrected.

Needs Python with `sounddevice` and `numpy` (`pip install sounddevice numpy`, in a venv), and the board running the bridge on the PC.

1. `python pc-call.py play 30` plays and records for 30 s.
1. `pwsh mtp.ps1 -List` lists the recordings; `pwsh mtp.ps1 -Name CALL0021.WAV -Dest <folder>` copies one through Windows' MTP shell and reports its size and time. Run it during `play` to copy during the call.
1. `python pc-call.py check <folder>/CALL0021.WAV` counts the breaks in the tone.

Compare a call without a copy with one during a copy, and the console's 10-second reports of both (`missed`, `skipped`, `repeated`). The bridge repeats or skips a sample when its downlink buffer drifts (`repeated`, `skipped`); each shows as one break, usually in the first seconds.

Windows keeps the file list it read when the MTP session opened: a recording made since then shows only after the board reconnects, such as with `pnputil /restart-device` on its USB device (elevated).
