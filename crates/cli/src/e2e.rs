//! 'vest e2e --local': a fresh standalone LEZ sequencer from the checkout at VEST_LEZ_VENDOR
//! (6aaabe5, 'sequencer_service' built), the vesting guest deployed, and the whole lifecycle with
//! assertions. Data and logs go to '$VEST_E2E_DIR/e2e-<n>' (default the system temp dir); the
//! sequencer is the child of this process and is killed at the end.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use lee::AccountId;
use lez_client::{key_account, Lez, TxOut};
use vesting::{host, schedule_id, Curve, Error, Params, Schedule};

use crate::{fee_summary, token_holding, token_send, Failure, Vest};
use lee_core::account::Actor;
use lez_client::PrivateSent;
use token_core::Message as TokenMsg;
use vesting::Asset;
use vesting_sdk::{check_private_target, PrivateRecipient, TargetError};

/// LOCAL DEV KEY (public constant): the account LEZ's local network config
/// funds at genesis. Creator, cancel/milestone authority and fee payer here.
const PAYER_KEY: &str = "10a26a9aec7d34b82364eeae45c5294dbb0a764b000b94eeb9b58511dc487c4d";
/// Bedrock funding key the standalone 'sequencer_service setup' takes (public, local only).
const FUNDING_PK: &str = "2e03b2eff5a45478e7e79668d2a146cf2c5c7925bce927f2b1c67f2ab4fc0d26";

struct Sequencer(Child);

impl Drop for Sequencer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

fn fresh_dir() -> Result<PathBuf> {
    let base = std::env::var("VEST_E2E_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("vest-e2e"));
    std::fs::create_dir_all(&base)?;
    for n in 1.. {
        let d = base.join(format!("e2e-{n}"));
        match std::fs::create_dir(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", d.display())),
        }
    }
    unreachable!()
}

fn start_sequencer(dir: &Path, port: u16, attempt: u32) -> Result<Sequencer> {
    let vendor = std::env::var("VEST_LEZ_VENDOR").map_err(|_| anyhow!("set VEST_LEZ_VENDOR to a LEZ 6aaabe5 checkout with target/release/sequencer_service built"))?;
    let mut c: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!(
        "{vendor}/lez/sequencer/service/networks/local.json"
    ))?)?;
    c["block_create_timeout"] = "2s".into();
    let cfg = dir.join("seq-config.json");
    std::fs::write(&cfg, c.to_string())?;
    let seq = format!("{vendor}/target/release/sequencer_service");
    let home = dir.join(format!("seqhome-{attempt}"));
    let st = Command::new(&seq)
        .arg("setup")
        .arg(&home)
        .arg("--config")
        .arg(&cfg)
        .args(["--funding-public-key", FUNDING_PK, "--create-channel"])
        .output()
        .with_context(|| format!("run {seq}"))?;
    ensure!(
        st.status.success(),
        "sequencer setup: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    let log = std::fs::File::create(dir.join("sequencer.log"))?;
    let child = Command::new(&seq)
        .arg("start")
        .arg(&home)
        .args([
            "--rpc-listen-address",
            &format!("127.0.0.1:{port}"),
            "--metrics-listen-address",
            "127.0.0.1:0",
        ])
        .env("RISC0_DEV_MODE", "1")
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("spawn sequencer")?;
    Ok(Sequencer(child))
}

fn key(hex_or_byte: &str) -> lee::PrivateKey {
    let b: [u8; 32] = hex::decode(hex_or_byte).unwrap().try_into().unwrap();
    lee::PrivateKey::try_new(b).unwrap()
}

fn step(name: &str, t: &TxOut) {
    println!("  [ok] {name:<34} {}", t.line());
}

struct Run {
    v: Vest,
}

impl Run {
    async fn now(&self) -> Result<u64> {
        Ok(self.v.lez.head().await?.1)
    }

    async fn sched(&self, id: AccountId) -> Result<Schedule> {
        self.v
            .schedule(id)
            .await?
            .ok_or_else(|| anyhow!("schedule {id} missing"))
    }

    async fn bal(&self, id: AccountId) -> Result<u128> {
        self.v.lez.balance(id).await
    }

    async fn ok(&mut self, name: &str, signer: AccountId, call: &host::Call) -> Result<TxOut> {
        let t = self
            .v
            .submit(signer, call, false)
            .await
            .map_err(|f| anyhow!("{name}: {f}"))?;
        ensure!(t.ok(), "{name}: included but reverted: {}", t.line());
        step(name, &t);
        Ok(t)
    }

    /// The call must be refused by the program with 'want'.
    async fn refused(
        &mut self,
        name: &str,
        signer: AccountId,
        call: &host::Call,
        want: Error,
    ) -> Result<()> {
        match self.v.submit(signer, call, false).await {
            Err(Failure::Program(e)) if e == want => {
                println!(
                    "  [ok] {name:<34} refused as expected: {}",
                    Failure::Program(e)
                );
                Ok(())
            }
            Err(f) => bail!("{name}: expected {want:?}, got {f}"),
            Ok(t) => bail!(
                "{name}: expected {want:?}, but it went through: {}",
                t.line()
            ),
        }
    }

    async fn wait_until(&self, ts: u64) -> Result<u64> {
        for _ in 0..600 {
            let now = self.now().await?;
            if now >= ts {
                return Ok(now);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        bail!("chain time did not reach {ts}")
    }
}

fn params(ben: AccountId, curve: Curve, total: u128, salt: u64) -> Params {
    Params {
        beneficiary: ben,
        total,
        curve,
        cancelable: true,
        transferable: false,
        cancel_authority: None,
        milestone_authority: None,
        salt,
        asset: vesting::Asset::Native,
    }
}

/// Waits until the sequencer answers; 'false' if it exited first (e.g. the port was taken).
async fn healthy(seq: &mut Sequencer, port: u16) -> Result<bool> {
    let lez = Lez::open(&format!("http://127.0.0.1:{port}"), &[])?;
    for _ in 0..120 {
        if seq.0.try_wait()?.is_some() {
            return Ok(false);
        }
        if lez.healthy().await && lez.head().await.is_ok() {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("sequencer not healthy after 60 s")
}

pub async fn run() -> Result<()> {
    let dir = fresh_dir()?;
    let name = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    println!("vest e2e --local: sequencer data/logs in $VEST_E2E_DIR/{name}");
    // a free port can be taken between probing and binding: retry on a new one
    let mut started = None;
    for attempt in 1..=3 {
        let port = free_port()?;
        let mut seq = start_sequencer(&dir, port, attempt)?;
        if healthy(&mut seq, port).await? {
            started = Some((seq, port));
            break;
        }
    }
    let (_seq, port) = started.ok_or_else(|| {
        anyhow!(
            "the sequencer did not start in 3 attempts (see $VEST_E2E_DIR/{name}/sequencer.log)"
        )
    })?;
    let r = lifecycle(port).await;
    match &r {
        Ok(()) => println!("\nvest e2e --local: PASS"),
        Err(e) => println!(
            "\nvest e2e --local: FAIL: {e:#}\n(sequencer log: $VEST_E2E_DIR/{name}/sequencer.log)"
        ),
    }
    r
}

async fn lifecycle(port: u16) -> Result<()> {
    let started = std::time::Instant::now();
    let (payer, ben, other) = (key(PAYER_KEY), key(&"b1".repeat(32)), key(&"0e".repeat(32)));
    let (creator, b, o) = (key_account(&payer), key_account(&ben), key_account(&other));
    let mut lez = Lez::open(&format!("http://127.0.0.1:{port}"), &[payer, ben])?;
    println!(
        "  sequencer up on 127.0.0.1:{port}; creator/payer {creator}, beneficiary {b}, other {o}"
    );

    // deploy
    let program = lez
        .deploy(methods::VESTING_ELF, creator)
        .await
        .context("deploy")?;
    ensure!(
        lez.deployed(program).await?,
        "program not found after deploy"
    );
    println!("  [ok] {:<34} program {program}", "deploy");
    let mut r = Run {
        v: Vest {
            lez,
            program,
            payer: Some(creator),
            // 'other' is never signed for: a fresh account, admitted by its public key when paid
            recipients: vec![lee::PublicKey::new_from_private_key(&other)],
        },
    };
    let sid = |salt| schedule_id(&program, &creator, salt);

    // create: linear (salt 1), milestones (salt 2), then a batch of 3 in one tx
    let t0 = r.now().await?;
    let lin = params(
        b,
        Curve::Linear {
            start: t0,
            cliff: t0,
            end: t0 + 60_000,
        },
        60_000,
        1,
    );
    r.ok(
        "create linear",
        creator,
        &host::create(program, creator, vec![lin.clone()]),
    )
    .await?;
    ensure!(
        r.sched(sid(1)).await? == Schedule::new(creator, lin).unwrap(),
        "linear schedule state"
    );
    ensure!(r.bal(sid(1)).await? == 60_000, "linear escrow");
    let ms = params(
        b,
        Curve::Milestones {
            amounts: vec![1_000, 2_000],
        },
        3_000,
        2,
    );
    r.ok(
        "create milestones",
        creator,
        &host::create(program, creator, vec![ms]),
    )
    .await?;
    ensure!(r.bal(sid(2)).await? == 3_000, "milestone escrow");
    let cliff = params(
        b,
        Curve::Linear {
            start: t0,
            cliff: t0 + 3_600_000,
            end: t0 + 7_200_000,
        },
        7_200,
        3,
    );
    let cancel = params(
        b,
        Curve::Linear {
            start: t0,
            cliff: t0,
            end: t0 + 600_000,
        },
        600_000,
        4,
    );
    let mut transfer = params(
        b,
        Curve::Linear {
            start: t0,
            cliff: t0,
            end: t0 + 60_000,
        },
        6_000,
        5,
    );
    transfer.transferable = true;
    r.ok(
        "create batch of 3",
        creator,
        &host::create(program, creator, vec![cliff.clone(), cancel, transfer]),
    )
    .await?;
    for (salt, total) in [(3, 7_200), (4, 600_000), (5, 6_000)] {
        ensure!(r.bal(sid(salt)).await? == total, "batch escrow salt {salt}");
        ensure!(
            r.sched(sid(salt)).await?.total == total,
            "batch schedule salt {salt}"
        );
    }

    // too-early claim (before the cliff): refused by the program, with the next unlock
    let now = r.now().await?;
    let early = host::claim(program, b, sid(3), b, now);
    r.refused(
        "claim before cliff (simulated)",
        b,
        &early,
        Error::NothingClaimable,
    )
    .await?;
    let next = r.sched(sid(3)).await?.next_unlock(now);
    ensure!(next == Some(cliff_of(&cliff)), "next unlock is the cliff");
    println!(
        "       next unlock {} (cliff, in {} s)",
        next.unwrap(),
        (next.unwrap() - now) / 1000
    );
    // the same claim sent anyway: included, reverted, fee charged, nothing moves
    let before = (r.sched(sid(3)).await?, r.bal(sid(3)).await?);
    let paid0 = r.bal(creator).await?;
    let t =
        r.v.submit(b, &early, true)
            .await
            .map_err(|f| anyhow!("send reverting claim: {f}"))?;
    ensure!(!t.ok(), "a claim before the cliff must revert on chain");
    let paid = paid0 - r.bal(creator).await?;
    ensure!(
        t.receipt
            .is_some_and(|x| x.fee.fee_base + x.fee.tip == paid && paid > 0),
        "the reverted claim's fee ({paid}) was charged to the payer as the receipt says"
    );
    ensure!(
        (r.sched(sid(3)).await?, r.bal(sid(3)).await?) == before,
        "a reverted claim changes nothing"
    );
    println!(
        "  [ok] {:<34} {} (reverted on chain, as expected)",
        "claim before cliff (sent anyway)",
        t.line()
    );

    // claim the linear schedule to a public account after time passes
    let now = r.wait_until(t0 + 15_000).await?;
    let want = r.sched(sid(1)).await?.claimable(now);
    let (o0, e0) = (r.bal(o).await?, r.bal(sid(1)).await?);
    r.ok(
        "claim linear -> other account",
        b,
        &host::claim(program, b, sid(1), o, now),
    )
    .await?;
    ensure!(want > 0, "something vested after 15 s");
    ensure!(
        r.bal(o).await? == o0 + want,
        "claimed amount reached the destination"
    );
    ensure!(
        r.bal(sid(1)).await? == e0 - want && r.sched(sid(1)).await?.claimed == want,
        "escrow and claimed track the claim"
    );
    println!("       claimed {want} at {now} into {o}");
    // nothing more at the same time
    r.refused(
        "second claim at the same now",
        b,
        &host::claim(program, b, sid(1), o, now),
        Error::NothingClaimable,
    )
    .await?;

    // milestones: signal 1, claim it
    r.refused(
        "claim milestones before signal",
        b,
        &host::claim(program, b, sid(2), b, 0),
        Error::NothingClaimable,
    )
    .await?;
    r.refused(
        "signal by the beneficiary",
        b,
        &host::signal_milestone(program, b, sid(2), 1),
        Error::Unauthorized,
    )
    .await?;
    r.ok(
        "signal milestone 1",
        creator,
        &host::signal_milestone(program, creator, sid(2), 1),
    )
    .await?;
    ensure!(
        r.sched(sid(2)).await?.signalled == 0b10,
        "milestone 1 signalled"
    );
    r.refused(
        "signal milestone 1 again",
        creator,
        &host::signal_milestone(program, creator, sid(2), 1),
        Error::AlreadySignalled,
    )
    .await?;
    let b0 = r.bal(b).await?;
    r.ok("claim milestone", b, &host::claim(program, b, sid(2), b, 0))
        .await?;
    ensure!(
        r.bal(b).await? == b0 + 2_000 && r.bal(sid(2)).await? == 1_000,
        "milestone 1 paid (fees on the payer)"
    );

    // cancel: unvested back to the creator, vested remainder still claimable
    let now = r.now().await?;
    let not_after = now + 60_000;
    let s = r.sched(sid(4)).await?;
    let vested = s.vested(not_after);
    r.ok(
        "cancel",
        creator,
        &host::cancel(program, creator, sid(4), creator, not_after),
    )
    .await?;
    let s = r.sched(sid(4)).await?;
    ensure!(
        s.cancelled && s.total == vested && s.refunded == 600_000 - vested,
        "cancel state: vested {vested}"
    );
    ensure!(
        r.bal(sid(4)).await? == vested,
        "escrow keeps only the vested part"
    );
    println!(
        "       refunded {} to the creator, vested {vested} stays claimable",
        s.refunded
    );
    r.refused(
        "cancel again",
        creator,
        &host::cancel(program, creator, sid(4), creator, not_after),
        Error::NotCancelable,
    )
    .await?;
    let b0 = r.bal(b).await?;
    r.ok(
        "claim vested remainder",
        b,
        &host::claim(program, b, sid(4), b, 0),
    )
    .await?;
    ensure!(
        r.bal(b).await? == b0 + vested && r.bal(sid(4)).await? == 0,
        "vested remainder paid out"
    );

    // make irrevocable, then cancel is refused
    r.ok(
        "make-irrevocable",
        creator,
        &host::make_irrevocable(program, creator, sid(1)),
    )
    .await?;
    ensure!(!r.sched(sid(1)).await?.cancelable, "irrevocable");
    let now = r.now().await?;
    r.refused(
        "cancel an irrevocable schedule",
        creator,
        &host::cancel(program, creator, sid(1), creator, now + 120_000),
        Error::NotCancelable,
    )
    .await?;

    // transfer the beneficiary position
    r.refused(
        "transfer a non-transferable one",
        b,
        &host::transfer_beneficiary(program, b, sid(1), o),
        Error::NotTransferable,
    )
    .await?;
    r.ok(
        "transfer-beneficiary",
        b,
        &host::transfer_beneficiary(program, b, sid(5), o),
    )
    .await?;
    ensure!(r.sched(sid(5)).await?.beneficiary == o, "beneficiary moved");
    let now = r.now().await?;
    r.refused(
        "old beneficiary claims",
        b,
        &host::claim(program, b, sid(5), b, now),
        Error::Unauthorized,
    )
    .await?;

    // private claim into the beneficiary's own private account: one privacy-preserving tx, the
    // credit applied inside the proof. The beneficiary declares and pays its fee, so it is funded
    // first through a public milestone claim (fees of that one on the creator).
    const FUND: u128 = 10_000_000_000;
    let fund = params(
        b,
        Curve::Milestones {
            amounts: vec![FUND],
        },
        FUND,
        6,
    );
    r.ok(
        "create funding schedule",
        creator,
        &host::create(program, creator, vec![fund]),
    )
    .await?;
    r.ok(
        "signal funding milestone",
        creator,
        &host::signal_milestone(program, creator, sid(6), 0),
    )
    .await?;
    r.ok(
        "claim funding (public)",
        b,
        &host::claim(program, b, sid(6), b, 0),
    )
    .await?;
    let t1 = r.now().await?;
    let p = params(
        b,
        Curve::Linear {
            start: t1,
            cliff: t1,
            end: t1 + 60_000,
        },
        60_000,
        7,
    );
    r.ok(
        "create for the private claim",
        creator,
        &host::create(program, creator, vec![p]),
    )
    .await?;
    // dev key of the beneficiary's private account (secret spending key), in memory only
    let private = r.v.lez.import_private([0x5a; 32]);
    let now = r.wait_until(t1 + 6_000).await?;
    // public claim --dry-run: claimable now, the wallet's fee estimate, payer balance check
    let rep =
        r.v.dry_run(b, &host::claim(program, b, sid(7), b, now))
            .await
            .map_err(|f| anyhow!("public dry run: {f}"))?;
    let (line, ok) = fee_summary(&rep, r.bal(creator).await?);
    ensure!(ok, "public dry run: {line}");
    println!(
        "  [ok] {:<34} claimable {}; {line}",
        "public claim --dry-run",
        r.sched(sid(7)).await?.claimable(now)
    );
    r.v.payer = None;
    match r.v.claim_private_own(b, sid(7), &private, now, true).await {
        Ok(PrivateSent::DryRun(rep)) => {
            let (line, ok) = fee_summary(&rep, r.bal(b).await?);
            println!("  [ok] {:<34} {line}", "private claim --dry-run");
            ensure!(ok, "dry run: payer cannot cover the private claim");
        }
        Ok(PrivateSent::Tx { tx, .. }) => bail!("dry run sent {}", tx.line()),
        Err(f) => bail!("private claim dry run: {f}"),
    }
    let want = r.sched(sid(7)).await?.claimable(now);
    let (e0, b0) = (r.bal(sid(7)).await?, r.bal(b).await?);
    let (tx, took) = match r.v.claim_private_own(b, sid(7), &private, now, false).await {
        Ok(PrivateSent::Tx { tx, prove_and_send }) => (tx, prove_and_send),
        Ok(PrivateSent::DryRun(_)) => bail!("private claim: got a dry run"),
        Err(f) => bail!("private claim: {f}"),
    };
    ensure!(tx.ok(), "private claim reverted: {}", tx.line());
    println!(
        "  [ok] {:<34} {} prove+send {:.1} s",
        "claim into own private account",
        tx.line(),
        took.as_secs_f64()
    );
    ensure!(want > 0, "something vested for the private claim");
    ensure!(
        r.bal(sid(7)).await? == e0 - want,
        "escrow debited by the private claim"
    );
    ensure!(
        r.sched(sid(7)).await?.claimed == want,
        "schedule records the private claim"
    );
    let fee = b0 - r.bal(b).await?;
    ensure!(
        tx.receipt
            .is_some_and(|x| x.fee.fee_base + x.fee.tip == fee),
        "the public beneficiary paid exactly the receipt's fee ({fee})"
    );
    ensure!(
        r.v.lez.private_committed(private.id) && r.v.lez.private_balance(private.id) == Some(want),
        "the owner's wallet sees {want} in the private account (local state, committed)"
    );
    println!("       {want} now in the private account (owner's local state, commitment on chain); beneficiary paid fee {fee}");
    // claim to any private account by its key material: a fresh alias plus a recovery binding
    // only the owner opens. The owner, in their own wallet, finds the pending credit and receives
    // it with a transaction that has no public part; its fee is paid inside the proof out of the
    // credit (so the amount is large here).
    let mut owner = Lez::open(&format!("http://127.0.0.1:{port}"), &[])?;
    let held = owner.import_private([0x6b; 32]);
    let to = PrivateRecipient {
        npk: held.npk,
        vpk: held.vpk.clone(),
    };
    let raw = lee::Recipient {
        opening: None,
        ..to.at([0; 32])
    };
    ensure!(
        check_private_target(&raw, false, false) == Err(TargetError::NotBlinded),
        "the SDK check refuses the unblinded private account id"
    );
    println!(
        "  [ok] {:<34} {}",
        "SDK check: unblinded target",
        TargetError::NotBlinded
    );
    let t2 = r.now().await?;
    const BIG: u128 = 6_000_000_000;
    let p = params(
        b,
        Curve::Linear {
            start: t2,
            cliff: t2,
            end: t2 + 60_000,
        },
        BIG,
        8,
    );
    r.ok(
        "create for claim --private-to",
        creator,
        &host::create(program, creator, vec![p]),
    )
    .await?;
    let now = r.wait_until(t2 + 6_000).await?;
    let want = r.sched(sid(8)).await?.claimable(now);
    let e0 = r.bal(sid(8)).await?;
    let (tx, took) = match r.v.claim_private_to(b, sid(8), &to, now, false).await {
        Ok(PrivateSent::Tx { tx, prove_and_send }) => (tx, prove_and_send),
        Ok(PrivateSent::DryRun(_)) => bail!("claim --private-to: got a dry run"),
        Err(f) => bail!("claim --private-to: {f}"),
    };
    ensure!(tx.ok(), "claim --private-to reverted: {}", tx.line());
    println!(
        "  [ok] {:<34} {} prove+send {:.1} s",
        "claim --private-to (alias)",
        tx.line(),
        took.as_secs_f64()
    );
    ensure!(
        r.bal(sid(8)).await? == e0 - want && r.sched(sid(8)).await?.claimed == want,
        "escrow and schedule track the alias claim"
    );
    let got = owner.receive(held.id).await?;
    ensure!(
        got.len() == 1 && got[0].1 == want,
        "the owner finds exactly the claimed credit ({want})"
    );
    let (rtx, _, rtook) = &got[0];
    ensure!(rtx.ok(), "receive reverted: {}", rtx.line());
    println!(
        "  [ok] {:<34} {} prove+send {:.1} s",
        "receive (owner, in-proof fee)",
        rtx.line(),
        rtook.as_secs_f64()
    );
    let pb = owner.private_balance(held.id).unwrap_or(0);
    let fee = rtx.receipt.map_or(0, |x| x.fee.fee_base + x.fee.tip);
    ensure!(pb > 0 && pb + fee <= want, "private balance {pb} is the credit {want} less the in-proof fee {fee} (and any held refund)");
    println!("       owner's private balance {pb} (credit {want}, receive fee {fee}; owner's local state)");

    r.v.payer = Some(creator);

    // token schedules: the escrow is the schedule account's holding under a fungible token
    // program deployed next to vesting
    let tp =
        r.v.lez
            .deploy(methods::TOKEN_ELF, creator)
            .await
            .context("token deploy")?;
    println!("  [ok] {:<34} token program {tp}", "token deploy");
    const SUPPLY: u128 = 1_000_000;
    let def = r.v.lez.new_key();
    let t = token_send(
        &mut r.v.lez,
        Some(creator),
        &[def, creator],
        Actor::new(def, tp),
        &[Actor::new(creator, tp)],
        &TokenMsg::NewDefinition {
            name: "VEST".into(),
            total_supply: SUPPLY,
            mint_authority: None,
            holding: creator,
        },
    )
    .await
    .map_err(|f| anyhow!("token new: {f}"))?;
    ensure!(t.ok(), "token new: {}", t.line());
    step("token new definition", &t);
    ensure!(
        tok(&r, tp, creator).await? == SUPPLY,
        "the creator holds the supply"
    );
    let asset = Asset::Token {
        program: tp,
        definition: def,
    };
    let t3 = r.now().await?;
    let tparams = |salt: u64, total: u128, len: u64| {
        let mut p = params(
            b,
            Curve::Linear {
                start: t3,
                cliff: t3,
                end: t3 + len,
            },
            total,
            salt,
        );
        p.asset = asset;
        p
    };
    r.ok(
        "create token linear",
        creator,
        &host::create(program, creator, vec![tparams(30, 60_000, 60_000)]),
    )
    .await?;
    r.ok(
        "create token batch of 2",
        creator,
        &host::create(
            program,
            creator,
            vec![tparams(31, 600_000, 600_000), tparams(32, 1_000, 60_000)],
        ),
    )
    .await?;
    ensure!(
        tok(&r, tp, creator).await? == SUPPLY - 661_000
            && tok(&r, tp, sid(30)).await? == 60_000
            && tok(&r, tp, sid(31)).await? == 600_000
            && tok(&r, tp, sid(32)).await? == 1_000
            && r.bal(sid(30)).await? == 0,
        "token escrows hold the totals; the creator's holding paid them; no native escrow"
    );
    ensure!(
        r.sched(sid(30)).await?.asset == asset,
        "the schedule records its asset"
    );

    // a claim to an account without a holding of the token: refused, nothing moves
    let now = r.wait_until(t3 + 6_000).await?;
    let before = (r.sched(sid(30)).await?, tok(&r, tp, sid(30)).await?);
    ensure!(
        r.v.check_destination(asset, o).await.is_err(),
        "the CLI check refuses a destination without a holding"
    );
    match r
        .v
        .submit(
            b,
            &host::claim_in(asset, program, b, sid(30), o, now),
            false,
        )
        .await
    {
        Ok(t) => bail!(
            "token claim to an account without a holding went through: {}",
            t.line()
        ),
        Err(_) => println!(
            "  [ok] {:<34} refused as expected (the simulation reverts in the token program)",
            "token claim, no holding"
        ),
    }
    ensure!(
        (r.sched(sid(30)).await?, tok(&r, tp, sid(30)).await?) == before,
        "a refused token claim changes nothing"
    );

    // the beneficiary initializes a holding, then claims tokens
    let t = token_send(
        &mut r.v.lez,
        Some(creator),
        &[b],
        Actor::new(b, tp),
        &[Actor::new(def, tp)],
        &TokenMsg::InitializeHolding { definition: def },
    )
    .await
    .map_err(|f| anyhow!("token init-holding: {f}"))?;
    ensure!(t.ok(), "token init-holding: {}", t.line());
    step("token init-holding (beneficiary)", &t);
    let now = r.now().await?;
    let want = r.sched(sid(30)).await?.claimable(now);
    let (e0, h0) = (tok(&r, tp, sid(30)).await?, tok(&r, tp, b).await?);
    r.ok(
        "claim tokens",
        b,
        &host::claim_in(asset, program, b, sid(30), b, now),
    )
    .await?;
    ensure!(
        want > 0 && tok(&r, tp, sid(30)).await? == e0 - want && tok(&r, tp, b).await? == h0 + want,
        "escrow holding down and beneficiary holding up by {want}"
    );
    println!("       claimed {want} tokens");

    // dry run of a token claim: claimable in tokens, the fee in native
    let now = r.now().await?;
    let rep =
        r.v.dry_run(b, &host::claim_in(asset, program, b, sid(31), b, now))
            .await
            .map_err(|f| anyhow!("token dry run: {f}"))?;
    let (line, ok) = fee_summary(&rep, r.bal(creator).await?);
    ensure!(ok, "token dry run: {line}");
    println!(
        "  [ok] {:<34} claimable {} tokens; {line}",
        "token claim --dry-run",
        r.sched(sid(31)).await?.claimable(now)
    );

    // cancel: the unvested tokens go back to the creator's holding
    let now = r.now().await?;
    let not_after = now + 60_000;
    let vested = r.sched(sid(31)).await?.vested(not_after);
    let c0 = tok(&r, tp, creator).await?;
    r.ok(
        "cancel token schedule",
        creator,
        &host::cancel_in(asset, program, creator, sid(31), creator, not_after),
    )
    .await?;
    ensure!(
        tok(&r, tp, creator).await? == c0 + (600_000 - vested)
            && tok(&r, tp, sid(31)).await? == vested,
        "refund {} to the creator's holding, {vested} stays in escrow",
        600_000 - vested
    );
    println!(
        "       refunded {} tokens to the creator, {vested} stay claimable",
        600_000 - vested
    );

    println!(
        "  lifecycle done in {:.0} s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

async fn tok(r: &Run, program: AccountId, id: AccountId) -> Result<u128> {
    Ok(token_holding(&r.v.lez, program, id)
        .await?
        .map_or(0, |h| h.balance))
}

fn cliff_of(p: &Params) -> u64 {
    match p.curve {
        Curve::Linear { cliff, .. } => cliff,
        Curve::Milestones { .. } => unreachable!(),
    }
}
