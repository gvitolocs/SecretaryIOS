import { Navigate, Route, Router } from "@solidjs/router";
import { lazy } from "solid-js";
import { render } from "solid-js/web";
import App from "./App";
import { registerServiceWorker } from "./lib/push";
import "./state/appearance";
import "./styles.css";
import "./styles/lucina-look.css";
// The frosted glass material, last so it wins over each surface's own rules.
import "./styles/glass.css";
// The shared layer (floating surfaces, chips, titles, back links), after the glass so popovers come out opaque.
import "./styles/ui.css";
import ChatView from "./views/Chat";
import ShoppingView from "./views/Shopping";
import { DesktopViewerHost } from "./components/DesktopViewer";
import { installDesktopViewer } from "./lib/desktopViewer";

const DealsMapView = lazy(() => import("./views/shopping/DealsMap"));
const PlaceMapView = lazy(() => import("./views/PlaceMap"));

const GymHome = lazy(() => import("./views/gym/GymHome"));
const WorkoutView = lazy(() => import("./views/gym/Workout"));
const HistoryView = lazy(() => import("./views/gym/History"));
const HistoryDetailView = lazy(() => import("./views/gym/HistoryDetail"));
const ProgressView = lazy(() => import("./views/gym/Progress"));
const ProgressDetailView = lazy(() => import("./views/gym/ProgressDetail"));
const WeightView = lazy(() => import("./views/Weight"));
const TrainingView = lazy(() => import("./views/Training"));
const ChatsView = lazy(() => import("./views/Chats"));
const PluginsView = lazy(() => import("./views/Plugins"));
const PluginStoreView = lazy(() => import("./views/PluginStore"));
const PluginPaneView = lazy(() => import("./views/PluginPane"));
const CalendarView = lazy(() => import("./views/Calendar"));
const LibraryView = lazy(() => import("./views/Library"));
const NotesView = lazy(() => import("./views/Notes"));
const KeepView = lazy(() => import("./views/Keep"));
const NClientView = lazy(() => import("./views/NClient"));
const LinksView = lazy(() => import("./views/Links"));
const ParcelsView = lazy(() => import("./views/Parcels"));
const TasksView = lazy(() => import("./views/Tasks"));
const DeskView = lazy(() => import("./views/Desk"));
const ModelsView = lazy(() => import("./views/Models"));
const MemosView = lazy(() => import("./views/Memos"));
const PrompterView = lazy(() => import("./views/Prompter"));
const NotebooksView = lazy(() => import("./views/Notebooks"));
const NotebookView = lazy(() => import("./views/Notebook"));
const PokemonView = lazy(() => import("./views/Pokemon"));
const ComputerView = lazy(() => import("./views/Computer"));
const PhoneView = lazy(() => import("./views/Computer").then((m) => ({ default: m.PhoneView })));
const MediaView = lazy(() => import("./views/Media"));
const GalleryView = lazy(() => import("./views/Gallery"));
const GalleryAlbumsView = lazy(() => import("./views/GalleryAlbums"));
const GalleryAlbumView = lazy(() => import("./views/GalleryAlbum"));
const GalleryPeopleView = lazy(() => import("./views/GalleryPeople"));
const GalleryPersonView = lazy(() => import("./views/GalleryPerson"));
const GalleryPetsView = lazy(() => import("./views/GalleryPets"));
const GalleryPetView = lazy(() => import("./views/GalleryPet"));
const GalleryCategoryView = lazy(() => import("./views/GalleryCategory"));
const GalleryPlaces = lazy(() => import("./views/GalleryPlaces"));
const GallerySharedLinksView = lazy(() => import("./views/GallerySharedLinks"));
const GalleryLabView = lazy(() => import("./views/GalleryLab"));
const GalleryDuplicatesView = lazy(() => import("./views/GalleryDuplicates"));
const FilmsView = lazy(() => import("./views/Films"));
const PixivView = lazy(() => import("./views/Pixiv"));
const InstagramView = lazy(() => import("./views/Instagram"));
const AgentsView = lazy(() => import("./views/Agents"));
const DriveView = lazy(() => import("./views/Drive"));
const SheetView = lazy(() => import("./views/Sheet"));
const ServerHealthView = lazy(() => import("./views/ServerHealth"));
const PokoinView = lazy(() => import("./views/Pokoin"));
const VoiceView = lazy(() => import("./views/Voice"));
const VoiceLearnView = lazy(() => import("./views/VoiceLearn"));
const NotificationsView = lazy(() => import("./views/ShellSheets").then((m) => ({ default: m.NotificationsView })));
const AccountView = lazy(() => import("./views/ShellSheets").then((m) => ({ default: m.AccountView })));
const SecretsView = lazy(() => import("./views/ShellSheets").then((m) => ({ default: m.SecretsView })));
const ViewerView = lazy(() => import("./views/Viewer"));
const ApproveView = lazy(() => import("./views/Approve"));
const ScanQrView = lazy(() => import("./views/ScanQr"));
const DecisionsView = lazy(() => import("./views/Decisions"));
const AboutView = lazy(() => import("./views/About"));
const DecisionDetailView = lazy(() => import("./views/DecisionDetail"));
const ApprovalsView = lazy(() => import("./views/Approvals"));
const ApprovalDetailView = lazy(() => import("./views/ApprovalDetail"));

// The service worker (Web Push, static asset cache). It never caches /v1, and Secretary Code gets none.
void registerServiceWorker();

const root = document.getElementById("root");
if (!root) throw new Error("#root missing");

render(
  () => (
    <Router root={App}>
      <Route path="/" component={ChatView} />
      <Route path="/calendar" component={CalendarView} />
      <Route path="/shopping">
        <Route path="/" component={ShoppingView} />
        <Route path="/map" component={DealsMapView} />
      </Route>
      <Route path="/map/place" component={PlaceMapView} />
      <Route path="/gym">
        <Route path="/" component={GymHome} />
        <Route path="/workout" component={WorkoutView} />
        <Route path="/history">
          <Route path="/" component={HistoryView} />
          <Route path="/:id" component={HistoryDetailView} />
        </Route>
        <Route path="/progress">
          <Route path="/" component={ProgressView} />
          <Route path="/:exerciseId" component={ProgressDetailView} />
        </Route>
      </Route>
      <Route path="/weight" component={WeightView} />
      <Route path="/training" component={TrainingView} />
      <Route path="/chats/:key?" component={ChatsView} />
      <Route path="/plugins" component={PluginsView} />
      {/* Ahead of /plugins/:id: the store is an app of its own, not a plugin id. */}
      <Route path="/plugins/store" component={PluginStoreView} />
      <Route path="/plugins/:id" component={PluginPaneView} />
      <Route path="/pokemon" component={PokemonView} />
      <Route path="/computer" component={ComputerView} />
      <Route path="/phone" component={PhoneView} />
      <Route path="/links" component={LinksView} />
      <Route path="/parcels/:id?" component={ParcelsView} />
      <Route path="/library/:id?" component={LibraryView} />
      <Route path="/notes/:key?" component={NotesView} />
      <Route path="/keep/*rest" component={KeepView} />
      <Route path="/nclient" component={NClientView} />
      <Route path="/reader" component={() => <Navigate href="/nclient" />} />
      <Route path="/tasks/:section?/:id?" component={TasksView} />
      <Route path="/desk" component={DeskView} />
      <Route path="/models/:id?" component={ModelsView} />
      <Route path="/memos/:id?" component={MemosView} />
      <Route path="/prompter/:id?" component={PrompterView} />
      <Route path="/notebooks" component={NotebooksView} />
      <Route path="/notebooks/:id" component={NotebookView} />
      <Route path="/media" component={() => <Navigate href="/gallery" />} />
      <Route path="/media/library" component={MediaView} />
      <Route path="/gallery" component={GalleryView} />
      <Route path="/gallery/trash" component={() => <GalleryView trash desktop />} />
      <Route path="/instagram/:username?" component={InstagramView} />
      <Route path="/agents/*rest" component={AgentsView} />
      <Route path="/gallery/archive" component={() => <GalleryView archive desktop />} />
      <Route path="/gallery/albums" component={GalleryAlbumsView} />
      <Route path="/gallery/album/:id" component={GalleryAlbumView} />
      <Route path="/gallery/people" component={GalleryPeopleView} />
      <Route path="/gallery/person/:id" component={GalleryPersonView} />
      <Route path="/gallery/pets" component={GalleryPetsView} />
      <Route path="/gallery/pet/:id" component={GalleryPetView} />
      <Route path="/gallery/category/:cat" component={GalleryCategoryView} />
      <Route path="/gallery/places" component={GalleryPlaces} />
      <Route path="/gallery/shared" component={GallerySharedLinksView} />
      <Route path="/gallery/lab" component={GalleryLabView} />
      <Route path="/gallery/duplicates" component={GalleryDuplicatesView} />
      <Route path="/films" component={FilmsView} />
      <Route path="/films/play/:id" component={FilmsView} />
      {/* A series is this page with one shelf open, at an address of its own (TC-C087). */}
      <Route path="/films/series/:series" component={FilmsView} />
      <Route path="/pixiv/:id?" component={PixivView} />
      <Route path="/drive/sheet/:id" component={SheetView} />
      <Route path="/drive/*rest" component={DriveView} />
      <Route path="/server-health/:section?" component={ServerHealthView} />
      <Route path="/pokoin/:section?" component={PokoinView} />
      <Route path="/voice/learn" component={VoiceLearnView} />
      <Route path="/voice/:id?/:tab?" component={VoiceView} />
      <Route path="/notifications" component={NotificationsView} />
      <Route path="/account" component={AccountView} />
      <Route path="/secrets" component={SecretsView} />
      <Route path="/viewer" component={ViewerView} />
      <Route path="/approve" component={ApproveView} />
      <Route path="/scan" component={ScanQrView} />
      <Route path="/decisions" component={DecisionsView} />
      <Route path="/about" component={AboutView} />
      <Route path="/decisions/:id" component={DecisionDetailView} />
      <Route path="/approvals" component={ApprovalsView} />
      <Route path="/approvals/:id" component={ApprovalDetailView} />
      <Route path="*" component={() => <Navigate href="/" />} />
    </Router>
  ),
  root,
);
// The gallery photo viewer for the desktop shell (window.lucinaViewer): outside the router,
// so it opens over any page.
const viewerRoot = document.createElement("div");
document.body.append(viewerRoot);
render(() => <DesktopViewerHost />, viewerRoot);
installDesktopViewer();
