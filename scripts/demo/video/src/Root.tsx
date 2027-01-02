import { Composition, Folder } from "remotion";
import { calculateDemoMetadata, Demo } from "./Demo";

const demos = [
  {
    id: "tmux-core",
    windowTitle: "tmux — neopane",
    subline: "Every window a real tmux pane.",
    alsoIn: "also zellij, herdr, the Herdr app and Rex",
  },
  {
    id: "zellij-core",
    windowTitle: "zellij — neopane",
    subline: "Every window a real zellij pane.",
    alsoIn: "also tmux, herdr, the Herdr app and Rex",
  },
  {
    id: "herdr-core",
    windowTitle: "herdr — neopane",
    subline: "Every window a real herdr pane.",
    alsoIn: "also tmux, zellij, the Herdr app and Rex",
  },
  {
    id: "rex-core",
    windowTitle: "Rex — neopane",
    subline: "Every window a real Rex block.",
    alsoIn: "also tmux, zellij, herdr and the Herdr app",
  },
  {
    id: "herdr-app-core",
    windowTitle: "Herdr — neopane",
    subline: "Every window a real Herdr app pane.",
    alsoIn: "also tmux, zellij, herdr and Rex",
  },
] as const;

export const RemotionRoot: React.FC = () => {
  return (
    <Folder name="Social">
      {demos.map((demo) => (
        <Composition
          key={demo.id}
          id={demo.id}
          component={Demo}
          width={1920}
          height={1080}
          fps={30}
          durationInFrames={1200}
          calculateMetadata={calculateDemoMetadata}
          defaultProps={{
            name: demo.id,
            windowTitle: demo.windowTitle,
            headline: "One Neovim.",
            subline: demo.subline,
            alsoIn: demo.alsoIn,
            music: null,
            musicVolume: 0.8,
            musicDrop: 12.05,
            bpm: 160,
            timeline: null,
          }}
        />
      ))}
    </Folder>
  );
};
