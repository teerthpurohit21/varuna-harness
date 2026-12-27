# Releasing Varuna on npm

People install a ready-made program and need no Rust: `npm install -g varuna`.

One name holds everything. `varuna@0.2.0` is a small starter. It asks npm for the
program of the user's system, such as `varuna@0.2.0-linux-x64`. Nothing runs
during the installation, because npm blocks that by default. The programs are
built by `.github/workflows/release.yml` for Linux and Mac, on Intel/AMD and ARM.
Windows is not supported yet, except inside WSL.

**Never publish a program built on your own computer.** It contains the name of
your home folder, and it needs a Linux as new as yours.

## Once

0. Settle the licence. `LICENSE` and `Cargo.toml` propose MIT. Whoever installs a
   version keeps the rights it came with, so this is hard to take back.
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
   If npm refuses the name `varuna` (somebody used it for two minutes in 2018), take
   `varuna-cli`: change `NAME` in `npm/pack.mjs` and the commands in `npm/README.md`,
   and run the workflow again.
3. Let the workflow publish from now on. Do this on the day of the second release:
   npm forgets the permission when it is not used within two days.

   ```bash
   npm trust github varuna --repo teerthpurohit21/varuna --file release.yml --allow-publish
   ```

4. On npmjs.com, in the package's settings under "Publishing access", choose
   "Require two-factor authentication and disallow tokens".

## Every release

1. Change `version` in `Cargo.toml`, run `cargo build`, and commit both files.
2. `git tag v0.2.1 && git push origin main v0.2.1`

The workflow stops when the tag and the version differ or a test fails. If it
fails while publishing, run it again: what is on npm already is left out.

## Mistakes

A version can never be replaced. Publish a higher one, and mark the bad one with
`npm deprecate varuna@0.2.1 "use 0.2.2"`. A package can be removed freely only in
its first 72 hours.

While the GitHub repository is private, npm cannot show the proof that a package
was built from this source, and a build uses the free GitHub minutes of the
account. Mac minutes count more than Linux ones.
