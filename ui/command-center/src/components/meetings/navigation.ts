/** Where a click on a person or a to-do goes. One place, so every surface agrees. */
import { navigateToTool, useCommandCenter } from '../../lib/store';

export function openPersonPage(entityUuid: string): void {
  useCommandCenter.getState().setPendingPersonNavigation({ entity_uuid: entityUuid });
  navigateToTool('people');
}

export function openCardOnBoard(projectId: string, cardId: string): void {
  useCommandCenter.getState().openCardOnBoard(projectId, cardId);
}
