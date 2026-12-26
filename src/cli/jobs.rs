//! Commands about jobs, and about the mails that some of them are for.

use super::args::Args;
use super::in_app;
use crate::app::{App, Application};
use crate::error::{Error, Result};
use crate::support::{StringExt, unblock};
use std::io::Read;

pub(super) async fn work(application: Application, args: Args) -> Result<()> {
    let queues = args.option("--queues").map(|names| names.split(',').map(|name| name.trim().to_string()).collect());
    let workers = args.number("--workers")?;
    // They are for this process only, and take precedence over the settings.
    let application = application.configure(|config| {
        config.jobs.queues = queues.unwrap_or(std::mem::take(&mut config.jobs.queues));
        config.jobs.workers = workers.unwrap_or(config.jobs.workers);
    });
    in_app(application, async |app: App| app.jobs().work().await).await
}

pub(super) async fn stats(app: App) -> Result<()> {
    println!("{}", app.jobs().stats().await?);
    Ok(())
}

pub(super) async fn failed(app: App, args: Args) -> Result<()> {
    let jobs = app.jobs().failed().await?;
    if jobs.is_empty() {
        println!("There are no failed jobs.");
    }
    for job in jobs {
        // A mail can have megabytes of attachments.
        let arguments = if args.has("--full") { job.arguments } else { job.arguments.as_str().truncate(200) };
        println!("#{} {} {arguments}", job.id, job.name);
        println!("  failed at {} after {} attempts: {}", job.failed_at.format("%Y-%m-%d %H:%M UTC"), job.attempts, job.error);
    }
    Ok(())
}

/// The id of a failed job, or none for all of them.
fn id_in(args: &Args) -> Result<Option<i64>> {
    let id = |text: &String| text.trim_start_matches('#').parse().map_err(|_| Error::msg(format!("{text:?} is not the id of a job")));
    args.plain.first().map(id).transpose()
}

pub(super) async fn retry(app: App, args: Args) -> Result<()> {
    match id_in(&args)? {
        Some(id) => app.jobs().retry(id).await.map(|_| println!("Job #{id} will be tried again")),
        None => app.jobs().retry_failed().await.map(|count| println!("Failed jobs that will be tried again: {count}")),
    }
}

pub(super) async fn discard(app: App, args: Args) -> Result<()> {
    match id_in(&args)? {
        Some(id) => app.jobs().discard(id).await.map(|_| println!("Job #{id} is forgotten")),
        None => app.jobs().discard_failed().await.map(|count| println!("Failed jobs that are forgotten: {count}")),
    }
}

pub(super) async fn clear(app: App) -> Result<()> {
    println!("Finished jobs that were removed: {}", app.jobs().clear_finished().await?);
    Ok(())
}

/// Something else than 75 would tell the mail server to send the mail back.
pub(super) async fn receive_mail(application: Application) -> Result<()> {
    let receive = async |app: App| {
        let mut source = Vec::new();
        let source = unblock(move || std::io::stdin().read_to_end(&mut source).map(|_| source)).await??;
        if source.is_empty() {
            return Err(Error::msg("there is no mail in the standard input"));
        }
        app.mailboxes().receive(source).await.map(|_| ())
    };
    if let Err(error) = in_app(application, receive).await {
        eprintln!("error: {error}");
        std::process::exit(75);
    }
    Ok(())
}
