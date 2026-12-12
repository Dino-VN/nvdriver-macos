# WindowServer sandbox vs. our user clients

Source: `/System/Library/Sandbox/Profiles/com.apple.WindowServer.sb` on macOS 26.7.3 (25G342), lines 62-92.
Read on 2026-12-09.

## What WindowServer may open

`(allow iokit-open ...)` lists exact classes (e.g. `AppleGraphicsControlClient`, `RootDomainUserClient`) plus
these class prefixes:

- `IOAccel` (Apple's IOAcceleratorFamily2 user clients: `IOAccelSharedUserClient2`, `IOAccelDevice2`, ...)
- `IOFramebuffer`, `IOMobileFramebuffer`, `IOSurface`, `IOHID`, `AppleDisplayManager`

Anything else is denied. Measured on the first hardware boot:
`Sandbox: WindowServer(201) deny(1) iokit-open-user-client NVDUserClient`.

## Consequence

A Metal plugin loaded inside WindowServer cannot reach `NVDCore` through `NVDUserClient`. To use NVDMetal for the
desktop, the accelerator's user clients must be the IOAcceleratorFamily2 kind (subclasses of Apple's `IOAccel*`
user-client classes), which is how shipping macOS GPU drivers are built. That means `NVDAccel` must link
`com.apple.iokit.IOAcceleratorFamily2` instead of only the public `IOAccelerator` KPI.

Renaming our own class to start with `IOAccel` just to pass the prefix filter is **not** an acceptable fix (it
sidesteps the sandbox policy instead of implementing the interface it expects).

## Status

- Offline probes on `IOSurfaceRoot` and `IOPMrootDomain` confirmed that exact and
  prefix filters match the user client's superclass names. [IOAccel2 design and probe](IOACCEL2-DESIGN.md)
- WindowServer integration remains unverified. Keep `nvdmetal=1` off during
  bring-up. [Install and test](INSTALL-AND-TEST.md)
