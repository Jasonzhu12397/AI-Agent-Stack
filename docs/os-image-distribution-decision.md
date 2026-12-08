# OS image distribution decision

Decision date: 2026-12-08. Baseline commit: `d5c545a5`.

The platform builds and boots exactly one host distribution family: **Ubuntu
24.04 LTS**. `deploy/os-image/profiles.json` enforces this in code by accepting
only the `ubuntu` family. This applies to EPH (`eph-live`), bare-metal Target
(`target-node`) and KubeVirt node/guest profiles. SUSE and Debian host-image
profiles are out of scope; they must not be reintroduced through a profile or
console option without a new decision record and matching tests.

The decision keeps one kernel, cloud-init, containerd and Kubernetes package
baseline across the EPH-to-Target chain, so an image verified in one stage is
not silently replaced by a different distribution in another stage. Workload
images are separate from this decision.
