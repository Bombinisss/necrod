# Contributing

Thanks for your interest in contributing to this independent Rust server reimplementation compatible with Project Zomboid.

This project is **source-available**, not OSI-defined open source. Please read the [license](LICENSE.md) and [license summary](LICENSE-SUMMARY.md) before working with the code.

## Official repository and contact

- Official repository: https://github.com/Bombinisss/necrod
- Maintainer / permission requests: antekbom@gmail.com

The Maintainer is Antoni Bombała. The repository above is the authoritative location for contributions and official releases.

## How to contribute

1. For substantial changes, open an issue or discussion first so we can agree on the intended behavior and architecture.
2. Fork the official repository using GitHub's built-in fork feature, in accordance with the platform's terms and the Project license.
3. Create a branch and make your changes. Private development and testing without other network users are allowed for noncommercial purposes.
4. Include tests and documentation where appropriate. Run the repository's applicable checks before submitting.
5. Open a pull request against the official repository. Describe the problem, the approach, how it was tested and any changes to compatibility or third-party materials.
6. Accept the [Contributor License Agreement](CLA.md) before your contribution can be merged.

Development forks and pull requests do not authorize deployment of modified network servers, independent release distribution or commercial use.

## Rust checks

When applicable to the repository and its toolchain, run these from the workspace root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Follow the actual project CI and toolchain configuration if it specifies different flags, features or additional checks. Do not include generated binaries, local secrets or private player data in a pull request.

## Contributor License Agreement

Every contributor whose code or other copyrightable work is to be merged must accept [CLA.md](CLA.md) through the Maintainer's designated acceptance process.

You retain copyright in your Contributions. The CLA gives the Maintainer sufficient licensing rights to use contributions in public and private versions and to license them under different terms, including future commercial licenses if otherwise permitted.

The Maintainer will record acceptance before merging. An automated CLA check can be used once configured; until then the Maintainer may use a documented manual process. Do not merge contributions with unresolved ownership or missing CLA acceptance. An employer or another rights holder may need to accept separately.

## Compatibility research and third-party material

- Implement functionality using original code. Describe the source of compatibility information in the pull request when relevant (for example, public documentation, your own lawful tests or protocol observations).
- Do not submit copied or translated proprietary Java implementation code, unapproved assets or material you lack rights to contribute. Any proposed use of original game files must be reviewed separately and recorded in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- Do not submit changes designed to bypass legitimate game ownership or authentication requirements, enable cheating, or facilitate unauthorized access.
- Identify every added dependency and its license. A dependency's public availability is not evidence that its terms are compatible with our source-available license or a future proprietary edition.
- Keep attribution, upstream license notices, and required source or redistribution information intact.

## Running and distributing modified servers

The Project license allows development forks and private noncommercial testing. It also allows noncommercial operation of unmodified versions, including limited operating-cost donations under section 3.

Before running a modified version that other users can access over a network, including an invite-only server for friends, request written permission from the Maintainer. Include:

- Your intended use and whether any fees, donations or other revenue are involved.
- The proposed public source repository and the version or commit you plan to run.
- A description of the changes and any new third-party materials.

Under section 6 of the Project license, approval must cover both operation and publication of the corresponding source. Publish the complete corresponding source for free before allowing other users to connect, keep it current while that version runs, and provide players with the repository link. Any activity outside the approved scope needs further written permission.

You need separate written permission for independent redistribution of binaries or source beyond the license's express exceptions and for commercial use. A fork, pull request, CLA signature, donation or source disclosure is not a substitute for that permission. Commercial licensing is not currently offered.

## Security and sensitive reports

Send suspected security vulnerabilities or sensitive licensing concerns privately to the Maintainer contact above. Avoid posting working exploits, credentials, private player data or proprietary third-party material in public issues.
