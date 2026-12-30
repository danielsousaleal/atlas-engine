# ATLAS benchmark results (measured)

All numbers below are measured on this machine by `atlas-benchmarks`; no values are extrapolated.

## Scenario A — 10 hosts, 100 VMs (seed 5351397, 100 VMs currently placed)

Generation: 0.0 ms; conversion to the C ABI layout: 0.0 ms.

| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ffd | ok | 0.0 | 0.0 | 0.0 | 4.0 | 8 | 99 | 1 | 84 | 0.4515 | 0.1016 | 0.4495 | 3.3 | 0.493 | 0.623 | 0.744 | 0.349 | yes |
| bfd | ok | 0.0 | 0.0 | 0.0 | 4.0 | 8 | 98 | 2 | 87 | 0.4560 | 0.0617 | 0.4729 | 3.3 | 0.490 | 0.616 | 0.735 | 0.346 | yes |
| wmrs | ok | 0.1 | 0.1 | 0.1 | 4.0 | 9 | 99 | 1 | 77 | 0.4974 | 0.1999 | 0.6157 | 3.6 | 0.456 | 0.569 | 0.686 | 0.312 | yes |
| sa | ok | 2.2 | 2.2 | 2.4 | 4.5 | 10 | 98 | 2 | 76 | 0.5205 | 0.0357 | 1.0000 | 3.8 | 0.426 | 0.522 | 0.642 | 0.274 | yes |
| exact | skipped | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: instance exceeds exact limits (vms 100 > 8, hosts 10 > 6) |

## Scenario B — 100 hosts, 5000 VMs (seed 5351397, 4982 VMs currently placed)

Generation: 0.5 ms; conversion to the C ABI layout: 0.2 ms.

| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ffd | ok | 1.5 | 1.5 | 1.9 | 5.8 | 100 | 4794 | 206 | 4711 | 0.5711 | 0.0031 | 0.9786 | 118.0 | 0.704 | 0.557 | 0.659 | 0.524 | yes |
| bfd | ok | 12.3 | 11.6 | 12.7 | 5.8 | 100 | 4445 | 555 | 4378 | 0.5838 | 0.0002 | 1.0000 | 117.1 | 0.690 | 0.549 | 0.638 | 0.498 | yes |
| wmrs | ok | 21.4 | 21.3 | 21.8 | 5.8 | 100 | 4794 | 206 | 4487 | 0.5627 | 0.0243 | 0.9698 | 119.3 | 0.703 | 0.557 | 0.659 | 0.524 | yes |
| sa | ok | 6.6 | 6.4 | 6.6 | 5.9 | 100 | 4921 | 79 | 4165 | 0.5565 | 0.1043 | 0.9708 | 119.3 | 0.707 | 0.560 | 0.675 | 0.538 | yes |
| exact | skipped | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: instance exceeds exact limits (vms 5000 > 8, hosts 100 > 6) |

## Scenario C — 1000 hosts, 50000 VMs (seed 5351397, 49901 VMs currently placed)

Generation: 5.0 ms; conversion to the C ABI layout: 1.9 ms.

| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ffd | ok | 46.2 | 45.2 | 49.6 | 17.5 | 1000 | 45958 | 4042 | 45808 | 0.5830 | 0.0002 | 1.0000 | 1201.0 | 0.716 | 0.539 | 0.651 | 0.514 | yes |
| bfd | ok | 207.2 | 205.7 | 207.9 | 17.5 | 1000 | 46230 | 3770 | 46073 | 0.5822 | 0.0002 | 1.0000 | 1202.3 | 0.717 | 0.539 | 0.653 | 0.516 | yes |
| wmrs | ok | 305.4 | 305.0 | 305.9 | 17.6 | 1000 | 46234 | 3766 | 46079 | 0.5822 | 0.0002 | 1.0000 | 1203.2 | 0.717 | 0.539 | 0.653 | 0.516 | yes |
| sa | ok | 253.7 | 252.3 | 255.6 | 21.1 | 1000 | 49373 | 627 | 17306 | 0.4134 | 0.1355 | 0.8953 | 1232.7 | 0.732 | 0.547 | 0.679 | 0.542 | yes |
| exact | skipped | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: instance exceeds exact limits (vms 50000 > 8, hosts 1000 > 6) |

## Scenario D — 5000 hosts, 250000 VMs (seed 5351397, 249578 VMs currently placed)

Generation: 38.9 ms; conversion to the C ABI layout: 9.0 ms.

| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ffd | ok | 878.0 | 857.1 | 891.3 | 68.9 | 5000 | 228000 | 22000 | 227516 | 0.5843 | 0.0002 | 1.0000 | 5970.2 | 0.710 | 0.533 | 0.647 | 0.511 | yes |
| bfd | ok | 2597.4 | 2585.9 | 2660.7 | 68.9 | 5000 | 227983 | 22017 | 227509 | 0.5844 | 0.0002 | 1.0000 | 5970.2 | 0.710 | 0.533 | 0.647 | 0.511 | yes |
| wmrs | ok | 2812.5 | 2740.8 | 2851.9 | 68.9 | 5000 | 227999 | 22001 | 227518 | 0.5843 | 0.0002 | 1.0000 | 5970.1 | 0.710 | 0.533 | 0.647 | 0.511 | yes |
| sa | ok | 5886.6 | 5867.9 | 5900.9 | 89.8 | 5000 | 246910 | 3090 | 87051 | 0.4160 | 0.1374 | 0.9062 | 6140.8 | 0.728 | 0.542 | 0.677 | 0.542 | yes |
| exact | skipped | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: instance exceeds exact limits (vms 250000 > 8, hosts 5000 > 6) |

## Scenario E — 10000 hosts, 1000000 VMs (seed 5351397, 998689 VMs currently placed)

Generation: 174.5 ms; conversion to the C ABI layout: 40.2 ms.

| Strategy | Status | Median ms | Min ms | Max ms | Peak RSS MB | Active hosts | Placed | Unplaced | Migrations | Objective | Waste | Fragmentation | Energy kW | Util CPU | Util RAM | Util Storage | Util Net | Valid |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ffd | ok | 3884.5 | 3801.8 | 3888.9 | 259.7 | 10000 | 781328 | 218672 | 779929 | 0.6031 | 0.0001 | 1.0000 | 20732.2 | 0.743 | 0.516 | 0.586 | 0.448 | yes |
| bfd | ok | 9169.4 | 9137.1 | 9234.8 | 259.7 | 10000 | 781611 | 218389 | 780225 | 0.6030 | 0.0001 | 1.0000 | 20735.8 | 0.743 | 0.516 | 0.586 | 0.448 | yes |
| wmrs | ok | 11028.5 | 11019.0 | 11040.5 | 259.7 | 10000 | 781662 | 218338 | 780266 | 0.6030 | 0.0001 | 1.0000 | 20735.6 | 0.743 | 0.516 | 0.586 | 0.448 | yes |
| sa | ok | 91219.5 | 85614.6 | 108452.0 | 319.1 | 10000 | 989862 | 10138 | 355307 | 0.4077 | 0.1202 | 0.8689 | 22258.4 | 0.796 | 0.546 | 0.679 | 0.544 | yes |
| exact | skipped | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | - | skipped: instance exceeds exact limits (vms 1000000 > 8, hosts 10000 > 6) |

