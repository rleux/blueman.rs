# AirDrop / AWDL on 5 GHz

Research and host results as of 2026-11-16. Owly checkout: `/home/mikhail-popov/git/owly`.

## Host and verified results

- Intel AX211, PCI `8086:51f1`, driver `iwlwifi`, kernel `7.3.3-070303-generic`; station `wlp0s20f3`.
- Firmware-managed regulatory domain: every enabled 5 GHz channel currently reports **No-IR**; remaining channels are disabled. DFS channels also require radar handling.
- **No-IR = No Initiating Radiation:** supported frequency does not imply permission to start an AP/IBSS cell there. Joining an existing AP can still work; normal station Wi-Fi on 149 does not establish IBSS support.
- Channel **6 / 2437 MHz**: iPhone discovery and file transfer work. Carrier loss was fixed by waiting for supplicant to finish releasing the station before changing its mode. Earlier fixes reuse the station when a separate IBSS interface is unsupported and retry transient bring-up `EBUSY`.
- Offline test `/home/mikhail-popov/Downloads/logs.TZaivs`: IBSS joins on **149 / 5745 MHz** and **44 / 5220 MHz** both returned `EINVAL` (22); fallback to 6 worked and Wi-Fi was restored. This is consistent with No-IR enforcement, but does not identify the exact rejecting kernel/driver check.
- `probe.json`'s `channel` is a preferred candidate, not proof of the active channel. Use `radio.log` and `iw` snapshots in `link-state.log`.

## Simultaneous Wi-Fi and AWDL

[Owly's shared mode](https://github.com/t4t5/owly/blob/main/README.md#modes) keeps the station connected and injects AWDL frames through a monitor interface on the AP's channel (6, 44 or 149), using the station to acknowledge incoming frames. Owly reports that the Intel cards it tested cannot inject while connected, so it uses exclusive mode on the AX211: Wi-Fi disconnects and an ad-hoc cell handles acknowledgments. A second Wi-Fi adapter can run AWDL while the AX211 remains connected.

This is an observed limitation of the tested software and devices, not proof that the AX211 hardware cannot support coexistence. AWDL scheduling and channel availability also need to be coordinated with the infrastructure connection.

## Apple channel evidence

| Channel | MHz | Evidence / limitation |
|---|---:|---|
| **44** | **5220** | Published iOS 26.x discovery/send/receive captures and successful iPhone/iPad uploads; strong transfer evidence. |
| **149** | **5745** | Modern successful iPhone transfer reports, including 80 MHz operation; strong transfer evidence. |
| **36** | **5180** | Captured iPhone channel sequences and regional Apple peer-to-peer documentation; fixed-channel AirDrop transfer remains unproven in the reviewed reports. |
| **157** | **5785** | Appears in an iPhone's idle sequence while associated with an AP on 157; no transfer pinned to 157 demonstrated. |
| **6** | **2437** | Established social/discovery and fallback channel; verified on this host. |

**6/44/149 are social channels, not an exhaustive description of Apple radio use.** AWDL advertises per-slot channel availability; infrastructure/AP time must not be mistaken for proven payload availability. Merely adding a channel to Owly's whitelist does not guarantee discovery or transfer.

Bonded-channel notation: **149+1 / 153−1** describes the same 40 MHz pair with different primaries; **149/80** spans 149–161, centered on 155 / 5775 MHz. **42 / 5210 MHz** conventionally denotes the 80 MHz center over primaries 36/40/44/48, not a standalone 20 MHz primary to request. Apple AirPlay examples are not automatically proof of iPhone AirDrop behavior. No reliable specific 6 GHz AWDL candidate was established in this research.

Sources:

- [Owly's real, anonymized iOS 26.x channel-44 capture corpus](https://github.com/t4t5/owly/tree/main/tests/captures).
- [Modern iPhone/iPad transfers and channel sequences, Owly issue 14](https://github.com/t4t5/owly/issues/14).
- [iOS 26 field observations, especially sections 38–40 and 47](https://github.com/jedbillyb/airdrop-mt7921/blob/main/docs/FINDINGS.md).
- [Joint Apple/Cisco deployment guidance, PDF page 44](https://www.cisco.com/c/en/us/products/collateral/wireless/access-points/enterprise-best-practices-ios-ipados-wp.pdf#page=44): AirDrop 149+1/153−1; regional 36/44 wording is in the peer-to-peer AirPlay discussion.
- [Apple deployment guide: peer-to-peer AirPlay, AirDrop and Continuity](https://support.apple.com/en-az/guide/deployment/dep9151c4ace/1/web/1.0): older guidance, not a current AirDrop protocol specification.
- [Original AWDL research, MobiCom 2018](https://arxiv.org/html/1808.03156): social channels, schedules and infrastructure coexistence; older device/OS measurements.

## Owly experiment and enforcement

Local `probe_no_ir` patch lets No-IR candidates reach the kernel; it **does not clear kernel flags or override firmware**. Disabled/radar candidates remain excluded. Rejected joins fall back; a successful join with no iPhone traffic does not automatically trigger fallback.

Experimental `/etc/owly/radio.toml` (template: `tools/airdrop-5ghz.toml`):

```toml
channels = [149, 44, 6]
probe_no_ir = true
```

Owly's AWDL channel/sequence types already represent other channels, but radio/config validation and fixed-channel setup restrict candidates to 6/44/149. Wider support needs attention to discovery, advertised schedules, operating classes and primary/center/width handling; general channel hopping is more than a whitelist edit.

Userspace has no unconditional No-IR override. Bypassing software enforcement requires patched kernel modules: either change the driver's regulatory flags/LAR behavior or change regulatory checks. IBSS creation **and monitor injection** check transmit permission; bypassing only the join check may be insufficient. Firmware may still reject transmission. Installed `iwlwifi` exposes no `lar_disable` parameter.

- [Linux regulatory processing](https://wireless.docs.kernel.org/en/latest/en/developers/regulatory/processing_rules.html).
- [Kernel regulatory/channel checks](https://github.com/torvalds/linux/blob/master/net/wireless/chan.c), [monitor injection checks](https://github.com/torvalds/linux/blob/master/net/mac80211/tx.c).
- [Intel MVM obtains regulatory channel profiles from firmware](https://github.com/torvalds/linux/blob/master/drivers/net/wireless/intel/iwlwifi/mvm/mac80211.c).

## Existing patch attempts

| Candidate | Approach | Evidence / relevance |
|---|---|---|
| [Linux Wi-Fi Hotspot LAR tooling](https://github.com/lakinduakash/linux-wifi-hotspot/blob/master/docs/howto/intel-5ghz-lar.md) | Small `iwlmvm lar_disable` patch, retaining Linux regulatory rules; build/sign/uninstall tooling. | Best narrow candidate to inspect first; hotspot-oriented, not proven AX211 IBSS/AWDL. |
| [TenkyuChimata/iwlwifi-lar-patched](https://github.com/TenkyuChimata/iwlwifi-lar-patched) | Restores driver/NVM LAR disabling; external Arch modules. | Claims AX211 testing without mode/traffic proof; adaptation needed for this kernel. [Issue 2](https://github.com/TenkyuChimata/iwlwifi-lar-patched/issues/2) reports continuing country-00 problems on another CNVi device. |
| [Mauragkas/iwlwifi-lar-disable](https://github.com/Mauragkas/iwlwifi-lar-disable) | Restores LAR control and skips No-IR flag assignment. | Direct software bypass; limited published hardware validation. |
| [linux-wireless-reg-unlocked](https://github.com/TenkyuChimata/linux-wireless-reg-unlocked) | Broad driver/NVM/regulatory overrides, including capabilities beyond No-IR. | AX211 claim, but substantially broader than needed; advertised capabilities need not work in firmware. |

Separate issue: an [October 2026 AX211 AWDL channel-44 report](https://lkml.rescloud.iu.edu/hypermail/linux/kernel/2610.1/04785.html) used firmware `89.123cf747.0` and Ubuntu kernel `7.0.0-38`. Its [MVM injection-rate fix](https://lkml.rescloud.iu.edu/hypermail/linux/kernel/2610.1/04783.html) corrected requested 12 Mbps frames being sent as 5.5 Mbps CCK, reportedly restoring unicast ACKs. **Not a No-IR bypass**; how channel 44 was enabled was not explained. Check matching kernel source before applying: 7.3.3 may already include it.

As of 2026-11-16, the patch was submitted but its acceptance or merge could not be confirmed. An Intel maintainer [asked for a readable sign-off name](https://lkml.iu.edu/2610.1/07982.html) on the companion MLD patch; that response does not establish the series' final status. The AX211 test used a locally modified kernel and did not demonstrate simultaneous Wi-Fi and AWDL.

No reviewed source proves the complete combination of No-IR bypass, 5 GHz IBSS and successful AirDrop on this exact host/kernel. AP/hostapd or other Intel-card success does not establish that combination.

## Next steps

1. Capture this iPhone's channel sequence, operating classes and actual radiotap frequencies during a working channel-6 transfer.
2. Inspect/adapt the narrow MVM LAR patch against the exact kernel source; keep a rollback module. No kernel/driver patch has been applied here.
3. Test 44 and 149 first after checking resulting channel flags; verify both IBSS state and real transfer. Consider 36/157 only with matching phone evidence.
4. Test radio changes from a local desktop terminal, since Wi-Fi interruption can disconnect Codex. Start a transfer through the applet and collect the applet and `airdrop-radio.service` logs. Incoming files go to XDG Downloads. Hardware validation remains necessary for 5 GHz and any driver patch.
