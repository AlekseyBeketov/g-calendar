## ADDED Requirements

### Requirement: The application and automated tests are implemented in Rust
At final cutover, all application runtime code, UI code, business logic, and automated tests SHALL be implemented in Rust. The distributable application SHALL launch the Rust executable and SHALL NOT require a Swift runtime or invoke the retired Swift implementation. Build, release, and packaging scripts SHALL remain shell scripts; they MAY be updated to build and package Rust artifacts.

#### Scenario: Build the Rust application bundle
- **WHEN** the maintainer runs the repository build command after final cutover
- **THEN** it compiles and packages the Rust application into the established `dist/g-calendar.app` path with the existing bundle identity and required resources

#### Scenario: Run automated tests after cutover
- **WHEN** the maintainer runs the repository test command after final cutover
- **THEN** the application and fixture tests execute through Cargo without compiling Swift sources

#### Scenario: Preserve shell-based release tooling
- **WHEN** the Rust application is packaged or release artifacts are prepared
- **THEN** the existing safety checks and release workflow remain in shell scripts, with no packaging logic reimplemented in Rust

### Requirement: Rust migration preserves current product capabilities and business rules
The migration SHALL preserve all currently implemented capabilities and constraints in the existing OpenSpec capability specifications, `docs/requirements.md`, `docs/ACCEPTANCE_CONTRACT.md`, and `docs/ui.md`. It SHALL NOT mark a behavior as migrated while the equivalent Rust flow, security boundary, and automated fixture coverage are missing. Google Tasks due SHALL remain date-only unless a separately verified public API capability changes that contract.

#### Scenario: Port a behavior slice
- **WHEN** an existing calendar, task, Google, local-data, notification, settings, or updater behavior is moved to Rust
- **THEN** the Rust implementation and corresponding synthetic regression tests pass before the Swift reference for that slice is retired

#### Scenario: Preserve explicit Google mutation boundaries
- **WHEN** Rust tests exercise a Google write flow
- **THEN** they use a fake transport and preserve explicit user intent, exact-resource read-back, durable unresolved-write recovery, and fixture-only automated writes

#### Scenario: Preserve demo isolation
- **WHEN** the Rust application starts in synthetic demo mode
- **THEN** it uses only fixture data and an isolated storage namespace, without accessing account credentials, personal cache, Google transports, notifications, or updater services

### Requirement: The macOS interface meets the approved visual and accessibility contract
The Rust interface SHALL follow `docs/ui.md` and the approved visual tokens, preserve the current calendar/task workflows, and expose primary navigation and actions to keyboard and assistive-technology users. The selected initial UI toolkit is egui/eframe with AccessKit; macOS-only application services SHALL be provided by Rust platform adapters. The toolkit choice SHALL pass a feasibility gate before broad screen migration.

#### Scenario: Verify the native prototype gate
- **WHEN** the first Rust application prototype is built on macOS
- **THEN** the app window, bundle identity, keyboard navigation, accessibility tree, appearance modes, and approved visual direction are checked before further UI ports are accepted

#### Scenario: Reach primary workflows without a pointer
- **WHEN** a keyboard or VoiceOver user navigates the calendar and task workspaces
- **THEN** selection, focus, labels, and supported actions remain understandable and reachable

#### Scenario: Toolkit does not meet the macOS gate
- **WHEN** the prototype cannot satisfy the approved accessibility or interaction requirements
- **THEN** broad UI migration pauses while the Rust macOS UI boundary is revised and the affected gate is rerun

### Requirement: Rust migration progress is incremental and evidence-based
The migration SHALL proceed through reviewable OpenSpec tasks with fixture parity gates. The Swift implementation MAY remain as a temporary behavioral reference until its Rust equivalent passes. Performance SHALL be compared using the same workload and measurement method before any optimization claim is made.

#### Scenario: A Rust slice fails parity
- **WHEN** a Rust slice differs from the current fixture or documented behavior
- **THEN** the slice remains incomplete and the mismatch is recorded for correction before cutover

#### Scenario: Compare performance
- **WHEN** optimized Rust and Swift builds are measured on the same synthetic workload
- **THEN** the report records environment, dataset, method, UI latency, memory, and launch results separately from network timing
