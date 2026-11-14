-- VM VNC/serial consoles share the terminal identity table; only shells own a tmux session.
ALTER TABLE resource.terminals
    ADD COLUMN kind text NOT NULL DEFAULT 'shell' CHECK (kind IN ('shell','vnc','serial')),
    ALTER COLUMN tmux_session DROP NOT NULL,
    ADD CONSTRAINT terminals_shell_session CHECK ((kind = 'shell') = (tmux_session IS NOT NULL));
-- Live facts of native objects (VMI phase/node/IPs, Task phase/queue reason).
ALTER TABLE resource.resource_projection ADD COLUMN observation jsonb;
