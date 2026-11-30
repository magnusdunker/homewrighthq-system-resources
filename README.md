# Systemressourcer til HomewrightHQ

En custom integration til [HomewrightHQ](https://github.com/magnusdunker/homewrighthq), der viser
CPU, hukommelse, diske, netværk og temperatur på den maskine, HomewrightHQ kører på, som sensorer.
Den kan også hente det hele på én gang med servicen `system_resources.snapshot`.

Den indbyggede *Systemovervågning* læser kun Linux' `/proc` og `/sys`. Denne integration bruger
[sysinfo](https://crates.io/crates/sysinfo) og virker også på Windows og macOS.

## Installation

*Indstillinger → Integrationer → Fra GitHub*, indsæt adressen på dette repository, og tilføj
derefter integrationen **Systemressourcer**. Vælg opdateringsinterval (5-3600 sekunder, standard 30)
og om der skal være en sensor pr. CPU-kerne. Begge kan ændres bagefter under indstillingerne.

## Sensorer

En sensor oprettes kun, når tallet kan læses på maskinen.

| Sensor | Enhed | Bemærkning |
|---|---|---|
| CPU-forbrug | % | Attributter: kerner, fysiske kerner, model og forbrug pr. kerne |
| CPU-frekvens | MHz | Gennemsnit over kernerne |
| CPU-kerne *n* | % | Kun med *En sensor pr. CPU-kerne*; oprettes slået fra |
| CPU-temperatur | °C | Ikke på Windows uden administrator, og ikke i Linux-sandkassen |
| CPU-belastning (1, 5, 15 min) | | Ikke på Windows |
| Hukommelse brugt | % | |
| Hukommelse i brug, Ledig hukommelse | MiB | |
| Swap brugt | % | Kun når der er swap |
| Disk *x* brugt, Disk *x* ledig | %, GiB | Én pr. rigtig disk. Kan diskene ikke ses, måles datamappens disk |
| Netværk ind, Netværk ud | kB/s | Alle netkort undtagen loopback og virtuelle |
| Processer | | Ikke i Linux-sandkassen |
| Sidste opstart | tidspunkt | Diagnostik |

Forsvinder et tal (fx en USB-disk, der tages ud), bliver sensoren utilgængelig, og en ny disk får
sine sensorer ved næste aflæsning.

## Hent det hele

```yaml
action: system_resources.snapshot
response_variable: res
```

giver værtsnavn, styresystem, kerne, arkitektur, oppetid, hukommelse og swap i bytes, diskene og
alle tallene med enheder og attributter. Integrationens diagnostik viser det samme.

## Linux-sandkassen

HomewrightHQ kører custom integrations i en sandkasse (Landlock eller et mount-namespace). Fra
HomewrightHQ 0.6.14 må et plugin læse `/proc/stat`, `/proc/meminfo`, `/proc/cpuinfo`,
`/proc/loadavg` og `/proc/uptime`, så CPU, hukommelse, belastning og oppetid virker. Temperaturer
(`/sys/class/thermal`, `/sys/class/hwmon`), andre processer og monteringstabellen kan sandkassen
ikke se. Der måles i stedet datamappens disk. Har du brug for temperaturen på en Pi, så brug den
indbyggede *Systemovervågning* ved siden af, eller slå sandkassen fra med `plugin_sandbox = false`
i `homewright.toml`.

## Udvikling

```sh
cargo test
cargo build --release
python3 scripts/smoke.py target/release/plugin 5   # spiller HomewrightHQ over for binæren
```

Uden Rust lokalt kan det bygges i Docker:

```sh
docker run --rm -v "$PWD:/src" -w /src rust:1 cargo test --release
```

Under udvikling: installer integrationen én gang fra GitHub, og kopier din build over `plugin`
(eller `plugin.exe`) i `custom_integrations/system_resources/`. Med `start.ps1 -Dev` genindlæser
HomewrightHQ integrationen af sig selv.

En release laves ved at pushe et tag `v*`. Workflowet bygger statiske musl-binærer til Linux
(x64 og arm64), Windows og macOS og lægger dem på releasen sammen med `homewright.json` og
oversættelserne.
