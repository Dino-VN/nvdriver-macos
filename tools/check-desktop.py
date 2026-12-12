#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Read NVD IORegistry properties and SkyLight activation logs, without IOServiceOpen."""

import argparse
import json
import plistlib
import subprocess
import sys
from pathlib import Path


def registry(cls, depth=1):
    data = subprocess.check_output(
        ["/usr/sbin/ioreg", "-a", "-l", "-r", "-c", cls, "-d", str(depth)]
    )
    return plistlib.loads(data) if data.strip() else []


def clients(entry, pid):
    # IOUserClientCreator on 25G342 is "pid 201, WindowServer" for pid 201.
    for child in entry.get("IORegistryEntryChildren", []):
        if child.get("IOUserClientCreator") == f"pid {pid}, WindowServer":
            yield child.get("IOObjectClass")
        yield from clients(child, pid)


def activation(events, pid):
    # A previous WindowServer process on this boot may have crashed or exited.
    relevant = (entry for entry in events if entry.get("processID") == pid
                and entry.get("subsystem") == "com.apple.SkyLight"
                and "compositor activated" in entry.get("eventMessage", "").lower())
    return max(relevant, key=lambda item: item.get("machTimestamp", 0), default={})


def report(pid, events, cores, framebuffers, accelerators, installed):
    event = activation(events, pid)
    message = event.get("eventMessage", "").strip().lower().rstrip(".")
    compositor = {"software compositor activated": "software",
                  "metal compositor activated": "metal"}.get(message, "unknown")
    display = cores[0].get("NVDDisplay", {}) if len(cores) == 1 else {}
    acc = accelerators[0] if len(accelerators) == 1 else {}
    owned = sorted(set(filter(None, clients(acc, pid))))
    plugin = (acc.get("MetalPluginName") == "NVDMetal" and
              acc.get("MetalPluginClassName") == "NVDMTLDevice")
    # Report correlation only. Even a queue open plus a Metal compositor
    # does not measure scanout, frame timing or correct presentation.
    return {
        "windowserver_pid": pid,
        "compositor": compositor,
        "activation": event.get("timestamp"),
        "scanout": {k: display.get(k) for k in ("Width", "Height", "Stride", "RefreshMilliHz")},
        "framebuffer_stages": [fb.get("NVDStage") for fb in framebuffers],
        "firmware_deferred": cores[0].get("NVDFirmwareDeferred") if len(cores) == 1 else None,
        "core_ready_property": cores[0].get("NVDMetalReady") if len(cores) == 1 else None,
        "plugin_advertised": plugin,
        "plugin_installed": installed,
        "display_pipe_enabled": acc.get("NVDDisplayPipeEnabled"),
        "display_pipe_ready": acc.get("NVDDisplayPipeReady"),
        "copied_frames_sample": acc.get("NVDPipeCopiedFrames"),
        "windowserver_pipe_client": "IOAccelDisplayPipeUserClient2" in owned,
        "windowserver_nvdaccel2_clients": owned,
        "metal_and_nvd_queue_observed": compositor == "metal" and "NVDAccel2DiagnosticQueue" in owned,
    }


def self_test():
    pid = 201
    def entry(owner, name, when):
        return dict(processID=owner, eventMessage=name + " compositor activated.",
                    machTimestamp=when, subsystem="com.apple.SkyLight")
    acc = dict(MetalPluginName="NVDMetal", MetalPluginClassName="NVDMTLDevice",
               IORegistryEntryChildren=[dict(IOObjectClass="NVDAccel2DiagnosticQueue",
                                              IOUserClientCreator="pid 201, WindowServer")])
    def check(events):
        return report(pid, events, [], [], [acc], True)
    events = [entry(201, "Metal", 10), entry(201, "Software", 20), entry(300, "Metal", 30)]
    assert check(events)["compositor"] == "software"
    assert not check(events)["metal_and_nvd_queue_observed"]
    assert check([])["compositor"] == "unknown"
    assert report(pid, [], [{"NVDFirmwareDeferred": True}], [], [], False)["firmware_deferred"]
    assert check(events[:1])["metal_and_nvd_queue_observed"]
    assert check(events)["copied_frames_sample"] is None
    acc.update(NVDDisplayPipeEnabled=True, NVDDisplayPipeReady=True, NVDPipeCopiedFrames=60)
    acc["IORegistryEntryChildren"].append(dict(IOObjectClass="IOAccelDisplayPipeUserClient2",
                                              IOUserClientCreator="pid 201, WindowServer"))
    assert check(events)["windowserver_pipe_client"] and check(events)["display_pipe_ready"]
    assert check(events)["copied_frames_sample"] == 60
    assert not check(events)["metal_and_nvd_queue_observed"]
    acc["IORegistryEntryChildren"][0]["IOUserClientCreator"] = "pid 2010, WindowServer"
    assert not check(events[:1])["metal_and_nvd_queue_observed"]
    print("PASS: current PID, activation order, fallback, absent logs and unrelated clients")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    if parser.parse_args().self_test:
        self_test()
        return
    pid = int(subprocess.check_output(["/usr/bin/pgrep", "-x", "WindowServer"]))
    raw = subprocess.check_output([
        "/usr/bin/log", "show", "--last", "boot", "--style", "ndjson", "--predicate",
        'process == "WindowServer" AND eventMessage CONTAINS[c] "compositor activated"',
    ], text=True)
    events = [json.loads(line) for line in raw.splitlines() if line.startswith("{")]
    result = report(pid, events, registry("NVDCore"), registry("NVDFramebuffer"),
                    registry("NVDAccel2", 3),
                    Path("/Library/GPUBundles/NVDMetal.bundle/Contents/MacOS/NVDMetal").is_file())
    if int(subprocess.check_output(["/usr/bin/pgrep", "-x", "WindowServer"])) != pid:
        sys.exit("WindowServer restarted during inspection. Please retry.")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (subprocess.CalledProcessError, OSError, ValueError, plistlib.InvalidFileException) as exc:
        sys.exit(f"Desktop inspection unavailable: {exc}")
