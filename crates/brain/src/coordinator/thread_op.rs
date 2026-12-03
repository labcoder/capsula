//! Thread changes go to the store as one write. The main thread takes a model choice like a
//! task, but has no Done run and takes its name from the assistant's setting.

use kumochi_protocol::message::ThreadOp;

use super::{Coordinator, Effect, StoreOp};
use crate::store::TitleSource;

impl Coordinator {
    pub(super) fn thread_op(&self, op: ThreadOp, effects: &mut Vec<Effect>) {
        let op = match op {
            ThreadOp::Rename { thread, .. } if thread == self.main_thread => {
                tracing::warn!(thread = thread.0, "a rename of the main thread was refused");
                return;
            }
            ThreadOp::Rename { thread, title } => StoreOp::SetTitle {
                thread,
                title,
                source: TitleSource::User,
                job: None,
            },
            ThreadOp::AcknowledgeDone { thread, .. } if thread == self.main_thread => return,
            ThreadOp::AcknowledgeDone { thread, run } => StoreOp::AcknowledgeTaskDone {
                session: self.model_session(),
                thread,
                run,
            },
            ThreadOp::SetModel {
                request,
                thread,
                choice,
            } => {
                self.set_model(request, thread, choice, effects);
                return;
            }
        };
        effects.push(Effect::Store(op));
    }
}

#[test]
fn saved_attention_from_a_lost_pair_cannot_reach_the_next_pair() {
    use kumochi_protocol::message::{ControlToShell, RunId, ThreadId};

    use super::{Input, Stale};

    let mut core = Coordinator::new(ThreadId(1), ThreadId(1), RunId(0), Vec::new());
    core.begin_session();
    let old_session = core.model_session();
    let old = Input::TaskAttentionRead {
        session: old_session,
        task: None,
        completed: None,
    };
    core.handle(Input::ShellLost).expect("lost");
    core.begin_session();

    assert_eq!(core.handle(old), Err(Stale));
    assert_eq!(
        core.handle(Input::TaskDoneAcknowledged {
            session: old_session,
        }),
        Err(Stale)
    );
    assert_eq!(
        core.handle(Input::TaskAttentionRead {
            session: core.model_session(),
            task: None,
            completed: None,
        }),
        Ok(vec![Effect::Control(ControlToShell::TaskAttention {
            task: None,
            completed: None,
        })])
    );
}
