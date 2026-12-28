# Releasing Varuna on npm

People install a ready-made program and need no Rust: `npm install -g varuna-harness`.

One name holds everything. `varuna-harness@0.2.0` is a small starter. It asks npm for the
program of the user's system, such as `varuna-harness@0.2.0-linux-x64`. Nothing runs
during the installation, because npm blocks that by default. The programs are
built by `.github/workflows/release.yml` for Linux and Mac, on Intel/AMD and ARM.
Windows on ARM has no program of its own yet.

GitHub gives this repository only an Intel Mac. It builds both Mac programs, but cannot
start the one for Apple chips. Start that one on a Mac with an Apple chip before you
publish: download `npm` from the trial run and look for `darwin-arm64`.

**Never publish a program built on your own computer.** It contains the name of
your home folder, and it needs a Linux as new as yours.

## Once

1. Make an account on <https://www.npmjs.com/signup>. Turn on two-factor
   authentication, which npm requires for publishing.
2. Run the `release` workflow by hand (Actions, release, Run workflow). It builds
   and tests everything, and publishes nothing. Then, in this folder:

   ```bash
   npm login
   gh run download <run id> --name npm --dir dist/npm
   node npm/publish.mjs dist/npm
   ```

   npm only lets a workflow publish a package that exists, so this first time is by hand.
   Done for 0.2.0 on 2026-12-28.
3. Let the workflow publish from now on. Do this on the day of the second release:
   npm forgets the permission when it is not used within two days.

   ```bash
   npm trust github varuna-harness --repo teerthpurohit21/varuna-harness --file release.yml --allow-publish
   ```

4. On npmjs.com, in the package's settings under "Publishing access", choose
   "Require two-factor authentication and disallow tokens".

## Every release

1. Change `version` in `Cargo.toml`, run `cargo build`, and commit both files.
2. `git tag v0.2.1 && git push origin main v0.2.1`

The workflow stops when the tag and the version differ or a test fails. If it
fails while publishing, run it again: what is on npm already is left out.

npm says "published" some minutes before anyone can install it. Check with
`npm view varuna-harness versions`.

## Mistakes

A version can never be replaced. Publish a higher one, and mark the bad one with
`npm deprecate varuna-harness@0.2.1 "use 0.2.2"`. A package can be removed freely only in
its first 72 hours.
