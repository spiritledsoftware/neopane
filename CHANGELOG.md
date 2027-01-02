# Changelog

## [0.3.3](https://github.com/spiritledsoftware/neopane/compare/v0.3.2...v0.3.3) (2027-01-02)


### Bug Fixes

* **input:** discard DCS replies, drop kitty functional releases, validate UTF-8 ([#356](https://github.com/spiritledsoftware/neopane/issues/356)) ([7e2e32a](https://github.com/spiritledsoftware/neopane/commit/7e2e32a570f5e1ce9c2727e938d02668629490ce)), refs [#355](https://github.com/spiritledsoftware/neopane/issues/355)

## [0.3.2](https://github.com/spiritledsoftware/neopane/compare/v0.3.1...v0.3.2) (2027-01-02)


### Bug Fixes

* resolve verified medium daemon, config, debug, CLI, and Lua bugs ([#349](https://github.com/spiritledsoftware/neopane/issues/349)) ([86644bb](https://github.com/spiritledsoftware/neopane/commit/86644bb4726c40a09b271b349aed60954b5b3866)), refs [#345](https://github.com/spiritledsoftware/neopane/issues/345)


### Documentation

* fix documentation drift across repo docs ([#342](https://github.com/spiritledsoftware/neopane/issues/342)) ([ad6e7fd](https://github.com/spiritledsoftware/neopane/commit/ad6e7fd2c79695121603fb499fef8b8014f9c953))
* trim AGENTS.md via progressive disclosure ([#353](https://github.com/spiritledsoftware/neopane/issues/353)) ([a300e92](https://github.com/spiritledsoftware/neopane/commit/a300e926077e4826dd9be8d9bcdaec6a42b32596))

## [0.3.1](https://github.com/spiritledsoftware/neopane/compare/v0.3.0...v0.3.1) (2026-12-25)


### Performance

* **test:** run local tests in parallel with cargo-nextest ([#335](https://github.com/spiritledsoftware/neopane/issues/335)) ([09b0ce4](https://github.com/spiritledsoftware/neopane/commit/09b0ce453157ed11f06e9db9440dcc0b5d8d3eb6))

## [0.3.0](https://github.com/spiritledsoftware/neopane/compare/v0.2.9...v0.3.0) (2026-12-20)


### Features

* **tern:** add built-in Tern pane provider ([#332](https://github.com/spiritledsoftware/neopane/issues/332)) ([0431696](https://github.com/spiritledsoftware/neopane/commit/0431696ff332106653c2b285b0af141533917bc7))

## [0.2.9](https://github.com/spiritledsoftware/neopane/compare/v0.2.8...v0.2.9) (2026-12-11)


### Bug Fixes

* **daemon:** gate closed_late on Capability::Close support ([#316](https://github.com/spiritledsoftware/neopane/issues/316)) ([14d8926](https://github.com/spiritledsoftware/neopane/commit/14d89264944fb3a36de086182b6baaad4d2b67b1)), closes [#308](https://github.com/spiritledsoftware/neopane/issues/308)
* **daemon:** revert ProviderFocus on failed focus act ([#324](https://github.com/spiritledsoftware/neopane/issues/324)) ([1a71003](https://github.com/spiritledsoftware/neopane/commit/1a71003c6040780275b34ac5d55be77e0e32a664)), closes [#307](https://github.com/spiritledsoftware/neopane/issues/307)
* **daemon:** track FocusGate ESC timestamps per pane ([#317](https://github.com/spiritledsoftware/neopane/issues/317)) ([b946344](https://github.com/spiritledsoftware/neopane/commit/b9463448e74a1f6ef1b4d93ed35d95c925bee02d)), closes [#309](https://github.com/spiritledsoftware/neopane/issues/309)
* **daemon:** track in-flight focus targets in ProviderFocus ([#320](https://github.com/spiritledsoftware/neopane/issues/320)) ([caa37ce](https://github.com/spiritledsoftware/neopane/commit/caa37ce5d9d015aceb3daa6a160d7c2bce52d8ab)), closes [#306](https://github.com/spiritledsoftware/neopane/issues/306)
* **herdr-app:** clear px and approx on zoomed pane in measure ([#321](https://github.com/spiritledsoftware/neopane/issues/321)) ([bd7938e](https://github.com/spiritledsoftware/neopane/commit/bd7938e59586085210317aa5cd5553c5a504868c)), closes [#312](https://github.com/spiritledsoftware/neopane/issues/312)
* **nvim:** drop pending bare ESC in Forwarder::discard ([#319](https://github.com/spiritledsoftware/neopane/issues/319)) ([7b44d0a](https://github.com/spiritledsoftware/neopane/commit/7b44d0adedbbd7ec8842a94f3df42de06cc1c4b6)), closes [#310](https://github.com/spiritledsoftware/neopane/issues/310)
* **nvim:** exclude WheelLeft and WheelRight from mouse grab in Forwarder::route ([#323](https://github.com/spiritledsoftware/neopane/issues/323)) ([8e0f804](https://github.com/spiritledsoftware/neopane/commit/8e0f804eea1f58a00636faf4fa2d3496714b7a9f)), closes [#311](https://github.com/spiritledsoftware/neopane/issues/311)
* **provider:** clear follows_reports on unsupported report_layout after events lines ([#322](https://github.com/spiritledsoftware/neopane/issues/322)) ([ed2f091](https://github.com/spiritledsoftware/neopane/commit/ed2f09113ef969afc9576eae6c911782dcb141a3)), closes [#313](https://github.com/spiritledsoftware/neopane/issues/313)

## [0.2.8](https://github.com/spiritledsoftware/neopane/compare/v0.2.7...v0.2.8) (2026-12-11)


### Bug Fixes

* **nvim:** use OptionSet modified instead of removed BufModifiedSet ([#314](https://github.com/spiritledsoftware/neopane/issues/314)) ([f93eff7](https://github.com/spiritledsoftware/neopane/commit/f93eff7391253eabfb21017c820a6b0ce66c36ae))

## [0.2.7](https://github.com/spiritledsoftware/neopane/compare/v0.2.6...v0.2.7) (2026-12-08)


### Documentation

* add product marketing context for neopane ([f91b798](https://github.com/spiritledsoftware/neopane/commit/f91b798ff3fb6177121e8d5f54bbbd8f12f4dd67))
* document supported multiplexers and pane providers ([6cee0d2](https://github.com/spiritledsoftware/neopane/commit/6cee0d2d8d48a94f676aa5cecf1deb118f6fac83))
* link linux tester reports to Discussion [#304](https://github.com/spiritledsoftware/neopane/issues/304) ([f53d9d0](https://github.com/spiritledsoftware/neopane/commit/f53d9d04aad8456af4eae2ffd51a536c4c5d6d1b))

## [0.2.6](https://github.com/spiritledsoftware/neopane/compare/v0.2.5...v0.2.6) (2026-12-08)


### Documentation

* **agents:** add test minimalism rule to AGENTS.md ([#301](https://github.com/spiritledsoftware/neopane/issues/301)) ([6fe4565](https://github.com/spiritledsoftware/neopane/commit/6fe456574f1d548c3c19c4cf576874e4a35cf189))

## [0.2.5](https://github.com/spiritledsoftware/neopane/compare/v0.2.4...v0.2.5) (2026-12-07)


### Documentation

* add logo and favicon assets and center the readme header ([#298](https://github.com/spiritledsoftware/neopane/issues/298)) ([348ac1f](https://github.com/spiritledsoftware/neopane/commit/348ac1f7a0aafcc606b07c4d5325746d452c49d3))

## [0.2.4](https://github.com/spiritledsoftware/neopane/compare/v0.2.3...v0.2.4) (2026-12-01)


### Bug Fixes

* **rex:** resolve Rex session from REX_BLOCK when REX_SESSION is unset ([#255](https://github.com/spiritledsoftware/neopane/issues/255)) ([db4f19c](https://github.com/spiritledsoftware/neopane/commit/db4f19c4615b52f96ecfb26eaf17c58ea0067f56))

## [0.2.3](https://github.com/spiritledsoftware/neopane/compare/v0.2.2...v0.2.3) (2026-11-25)


### Documentation

* **agents:** run targeted checks, leave the full suite to CI ([#250](https://github.com/spiritledsoftware/neopane/issues/250)) ([e2a4b98](https://github.com/spiritledsoftware/neopane/commit/e2a4b98ec0bd162b2c9dc8ff031e683af1e36665))

## [0.2.2](https://github.com/spiritledsoftware/neopane/compare/v0.2.1...v0.2.2) (2026-11-18)


### Documentation

* drop research notes no planned work needs ([#246](https://github.com/spiritledsoftware/neopane/issues/246)) ([1c1b5fb](https://github.com/spiritledsoftware/neopane/commit/1c1b5fb5203f2d1abc8ecc14c4a8c63d5e028cd9))

## [0.2.1](https://github.com/spiritledsoftware/neopane/compare/v0.2.0...v0.2.1) (2026-11-18)


### Bug Fixes

* **herdr-app:** find waits for the doc to show the attach's pane ([#233](https://github.com/spiritledsoftware/neopane/issues/233)) ([8633456](https://github.com/spiritledsoftware/neopane/commit/8633456f27b9bb695b75028a0849bb996e7c82c0))
* say why an attach has no tty ([#238](https://github.com/spiritledsoftware/neopane/issues/238)) ([5417931](https://github.com/spiritledsoftware/neopane/commit/5417931735603edbabc4449b1c5f253a0a08fed9))
* **tmux:** events waits until tmux lists its waiters before it reads ([#242](https://github.com/spiritledsoftware/neopane/issues/242)) ([b5fb2ed](https://github.com/spiritledsoftware/neopane/commit/b5fb2ed1e628079ceaf667841625ec8aac903116))
* **tmux:** read the layout again after a pane resizes with no layout change ([#237](https://github.com/spiritledsoftware/neopane/issues/237)) ([7ed9345](https://github.com/spiritledsoftware/neopane/commit/7ed9345d518a76af59caeef0a99bd75e0c2fec42))

## [0.2.0](https://github.com/spiritledsoftware/neopane/compare/v0.1.0...v0.2.0) (2026-11-18)


### Features

* relay program status (OSC 7501) from terminal buffers to the Neovim panes showing them (ADR 0021) ([#224](https://github.com/spiritledsoftware/neopane/issues/224)) ([c95ece5](https://github.com/spiritledsoftware/neopane/commit/c95ece57438d78ecd8ec5889ed8c75806dc47405))


### Bug Fixes

* find a command ended when macOS reports its exit before it can be reaped ([#228](https://github.com/spiritledsoftware/neopane/issues/228)) ([a9dbad2](https://github.com/spiritledsoftware/neopane/commit/a9dbad2cec465594d6c5995bc628a18e15ee56ae))
* **herdr:** give a lone pane's pty back the column herdr keeps after a focus ([#229](https://github.com/spiritledsoftware/neopane/issues/229)) ([d2a5b2e](https://github.com/spiritledsoftware/neopane/commit/d2a5b2ebadf7bc6b657ca8104e2a03717935d377))
* three bugs (command ends, attach exits, herdr tab pages a column short), three flaky tests, CI runs every target ([#223](https://github.com/spiritledsoftware/neopane/issues/223)) ([99aa16b](https://github.com/spiritledsoftware/neopane/commit/99aa16b7acf0e3aa56caec3b425dfc9fde432c61))
