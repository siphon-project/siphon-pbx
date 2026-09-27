// The drawer over the inspector where a block's schedule, queue or prompt is made, or the one it names is
// changed, with the same forms the Schedules, Queues and Prompts pages use. The id of what it makes is
// handed back to be picked in the block.

import { Drawer } from "../components/Drawer";
import { Modal } from "../components/Modal";
import type { Directory } from "../directory";
import { PromptEditor } from "../resources/PromptEditor";
import { PromptFromTextField } from "../resources/PromptFromText";
import { PromptAudio, PromptUpload } from "../resources/PromptUpload";
import { QueueEditor } from "../resources/QueueEditor";
import { ScheduleEditor, useOrganisationZone } from "../resources/ScheduleEditor";
import { type OpenedResource, resourceKind } from "./drawer";

export function ResourceDrawer({
  opened,
  directory,
  onCreated,
  onClose,
}: {
  opened: OpenedResource;
  directory: Directory;
  /** Told of the id of what the drawer made. */
  onCreated: (id: string) => void;
  onClose: () => void;
}) {
  const { id } = opened;
  // A saved one that is no longer in the directory (deleted from the drawer itself) shows nothing.
  switch (resourceKind(opened.field)) {
    case "schedule": {
      if (id === null) return <NewSchedule onCreated={onCreated} onClose={onClose} />;
      const record = directory.schedules.find((schedule) => schedule.id === id);
      return record ? <ScheduleEditor record={record} frame={Drawer} onClose={onClose} /> : null;
    }
    case "queue": {
      if (id === null) {
        return <QueueEditor record={null} frame={Drawer} onCreated={(created) => onCreated(created.id)} onClose={onClose} />;
      }
      const record = directory.queues.find((queue) => queue.id === id);
      return record ? <QueueEditor record={record} frame={Drawer} onClose={onClose} /> : null;
    }
    case "prompt": {
      if (id === null) {
        return <PromptUpload file={null} frame={Drawer} onUploaded={(prompt) => onCreated(prompt.id)} onClose={onClose} />;
      }
      const prompt = directory.prompts.find((candidate) => candidate.id === id);
      return prompt ? (
        <PromptEditor prompt={prompt} title={prompt.name} frame={Drawer} onClose={onClose}>
          <PromptAudio prompt={prompt} />
          {/* Rewriting from text opens as a dialog over the drawer, not in it: the drawer is already
              the flow editor's own panel. */}
          <PromptFromTextField prompt={prompt} dialog={Modal} />
        </PromptEditor>
      ) : null;
    }
  }
}

/** A new schedule starts in the organisation's time zone, so its form opens once that has been read. */
function NewSchedule({ onCreated, onClose }: { onCreated: (id: string) => void; onClose: () => void }) {
  const zone = useOrganisationZone();
  if (zone === null) return null;
  return (
    <ScheduleEditor record={null} organisationZone={zone} frame={Drawer} onCreated={(created) => onCreated(created.id)} onClose={onClose} />
  );
}
